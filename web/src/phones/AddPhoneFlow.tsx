import { useId, useRef, useState, type ReactNode, type SubmitEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { PairingWindow, Phone } from '@/api/generated'
import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import type { IconName } from '@/lib/icons'
import { useNow } from '@/lib/use-now'
import { useStepFocus } from '@/lib/use-step-focus'
import { cn } from '@/lib/utils'
import { formatWhen } from '@/phones/format'
import { GUEST_STAYS, guestUntil, MAX_PHONE_NAME_CHARS, minutesUntil, type GuestStay } from '@/phones/logic'
import {
  chooseGrant,
  closeAddFlow,
  removePhone,
  renamePhone,
  restartAddFlow,
  showCodeAgain,
  submitPin,
  usePhonesStore,
  type AddFlow,
  type Grant,
} from '@/phones/phones-store'
import { PinPad } from '@/phones/PinPad'
import { PinPrompt } from '@/phones/PinPrompt'
import { QrCode } from '@/phones/QrCode'

/** One calm message in the middle of the screen, with its buttons below. */
function Message({
  icon,
  tone = 'muted',
  title,
  body,
  children,
}: {
  icon: IconName
  tone?: 'muted' | 'success' | 'warning'
  title: string
  body?: string
  children?: ReactNode
}) {
  return (
    <div className="mx-auto flex w-full max-w-xl flex-col items-center gap-6 text-center short-wide:gap-3">
      <span
        className={cn(
          'flex size-20 items-center justify-center rounded-3xl short-wide:size-12 short-wide:rounded-2xl',
          tone === 'muted' && 'bg-muted text-muted-foreground',
          tone === 'success' && 'bg-primary/15 text-primary',
          tone === 'warning' && 'bg-warning/15 text-warning-strong',
        )}
      >
        <Icon name={icon} className="size-10 short-wide:size-7" />
      </span>
      <div className="flex flex-col gap-2">
        <h3 data-step-heading tabIndex={-1} className="text-3xl font-semibold text-balance outline-none short-wide:text-2xl">
          {title}
        </h3>
        {body !== undefined && <p className="text-lg text-pretty text-muted-foreground">{body}</p>}
      </div>
      {children}
    </div>
  )
}

function BigChoice({
  icon,
  title,
  hint,
  selected,
  onSelect,
}: {
  icon: IconName
  title: string
  hint: string
  selected: boolean
  onSelect: () => void
}) {
  return (
    <Button
      variant={selected ? 'default' : 'secondary'}
      aria-pressed={selected}
      className="h-auto min-h-24 flex-1 justify-start gap-4 p-5 text-left whitespace-normal short-wide:min-h-20 short-wide:py-3"
      onClick={onSelect}
    >
      <Icon name={icon} className="size-9" />
      <span className="flex flex-col gap-1">
        <span className="text-xl font-semibold">{title}</span>
        <span className="text-base font-normal opacity-80">{hint}</span>
      </span>
    </Button>
  )
}

/** "Who is it for?": someone who lives here (maybe with settings), or a guest until some time. */
function WhoStep({ busy, failed }: { busy: boolean; failed: boolean }) {
  const { t, i18n } = useTranslation()
  const now = useNow('minute')
  const adminSwitchId = useId()
  const [kind, setKind] = useState<'member' | 'guest'>('member')
  const [admin, setAdmin] = useState(false)
  const [stay, setStay] = useState<GuestStay>('tonight')

  const next = () => {
    const grant: Grant =
      kind === 'guest'
        ? { role: 'guest', until: guestUntil(stay, new Date()).toISOString() }
        : { role: admin ? 'admin' : 'member' }
    void chooseGrant(grant)
  }

  return (
    <div className="mx-auto flex w-full max-w-3xl flex-col gap-6 short-wide:gap-4">
      <h3 data-step-heading tabIndex={-1} className="text-center text-3xl font-semibold outline-none short-wide:text-2xl">
        {t('phones.who.title')}
      </h3>
      <div role="group" aria-label={t('phones.who.title')} className="flex flex-col gap-3 md:flex-row">
        <BigChoice
          icon="household"
          title={t('phones.who.member')}
          hint={t('phones.who.memberHint')}
          selected={kind === 'member'}
          onSelect={() => {
            setKind('member')
          }}
        />
        <BigChoice
          icon="guest"
          title={t('phones.who.guest')}
          hint={t('phones.who.guestHint')}
          selected={kind === 'guest'}
          onSelect={() => {
            setKind('guest')
          }}
        />
      </div>

      {kind === 'member' ? (
        <label
          htmlFor={adminSwitchId}
          className="flex min-h-20 cursor-pointer items-center gap-4 rounded-xl border border-border p-4"
        >
          <Icon name="can_change_settings" className="size-8 shrink-0 text-muted-foreground" />
          <span className="flex flex-1 flex-col gap-0.5">
            <span className="text-xl font-medium">{t('phones.who.admin')}</span>
            <span className="text-base text-muted-foreground">{t('phones.who.adminHint')}</span>
          </span>
          <Switch id={adminSwitchId} size="lg" checked={admin} onCheckedChange={setAdmin} />
        </label>
      ) : (
        <div className="flex flex-col gap-2">
          <h4 className="text-base font-medium text-muted-foreground">{t('phones.who.stayTitle')}</h4>
          <div role="group" aria-label={t('phones.who.stayTitle')} className="flex flex-col gap-3 sm:flex-row">
            {GUEST_STAYS.map((option) => (
              <Button
                key={option}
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

      <p role="alert" className="min-h-6 text-center text-base font-medium text-destructive">
        {failed ? t('phones.who.failed') : null}
      </p>

      <Button
        className="mx-auto h-auto min-h-16 w-full max-w-md gap-3 text-xl aria-busy:opacity-100"
        disabled={busy}
        aria-busy={busy || undefined}
        onClick={next}
      >
        <BusyIcon busy={busy} className="size-6" />
        {kind === 'guest' ? t('phones.who.showCode') : t('phones.who.next')}
      </Button>
    </div>
  )
}

function CodeStep({ grant, window }: { grant: Grant; window: PairingWindow }) {
  const { t, i18n } = useTranslation()
  const now = useNow('second')
  const minutes = minutesUntil(window.closes_at, now)
  const forWhom =
    grant.role === 'guest'
      ? t('phones.code.forGuest', { when: formatWhen(new Date(grant.until), now, i18n.language) })
      : t(grant.role === 'admin' ? 'phones.code.forAdmin' : 'phones.code.forMember')

  return (
    <div className="mx-auto flex w-full max-w-5xl flex-col items-center gap-8 md:flex-row md:justify-center md:gap-12">
      <QrCode
        matrix={window.qr}
        label={t('phones.code.label')}
        fallback={t('phones.code.unreadable')}
        className="w-[min(80vw,48dvh)] shrink-0 md:w-[min(44vw,62dvh)]"
      />
      <div className="flex max-w-md flex-col gap-6">
        <h3 data-step-heading tabIndex={-1} className="text-3xl font-semibold text-balance outline-none">
          {t('phones.code.title')}
        </h3>
        <ol className="flex flex-col gap-4">
          {(['step1', 'step2', 'step3'] as const).map((step, index) => (
            <li key={step} className="flex items-center gap-4 text-xl">
              <span
                aria-hidden
                className="flex size-11 shrink-0 items-center justify-center rounded-full bg-primary text-xl font-semibold text-primary-foreground"
              >
                {index + 1}
              </span>
              {t(`phones.code.${step}`)}
            </li>
          ))}
        </ol>
        <div className="flex flex-col gap-1 text-base text-muted-foreground">
          <p>{forWhom}</p>
          {minutes > 0 && <p>{t('phones.code.closesIn', { value: minutes })}</p>}
        </div>
      </div>
    </div>
  )
}

/** "<name> added · Undo", then "Whose phone is this?". */
function AddedStep({ phone }: { phone: Phone }) {
  const { t } = useTranslation()
  const inputId = useId()
  const [name, setName] = useState('')
  const [busy, setBusy] = useState<'name' | 'undo' | null>(null)

  const saveName = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (name.trim() === '' || busy !== null) return
    setBusy('name')
    // Added through this screen: the PIN typed for it is not asked again.
    void renamePhone(phone, name).then((outcome) => {
      setBusy(null)
      if (outcome === 'done') {
        setName('')
        toast.success(t('phones.added.nameSaved'))
      } else if (outcome === 'failed') toast.error(t('phones.renameFailed'))
    })
  }

  const undo = () => {
    if (busy !== null) return
    setBusy('undo')
    void removePhone(phone).then((outcome) => {
      setBusy(null)
      if (outcome === 'failed') toast.error(t('phones.removeFailed', { name: phone.name }))
      if (outcome !== 'done') return
      toast.success(t('phones.added.undone', { name: phone.name }))
      restartAddFlow()
    })
  }

  return (
    <Message icon="success" tone="success" title={t('phones.added.title', { name: phone.name })}>
      <Button
        variant="secondary"
        className="h-auto min-h-14 gap-2 px-6 text-lg"
        disabled={busy !== null}
        onClick={undo}
      >
        <BusyIcon busy={busy === 'undo'} name="undo" className="size-5" />
        {t('phones.added.undo')}
      </Button>

      <form onSubmit={saveName} className="flex w-full flex-col gap-2 rounded-xl border border-border p-4 text-left">
        <label htmlFor={inputId} className="text-xl font-medium">
          {t('phones.added.whose')}
        </label>
        <p className="text-base text-muted-foreground">{t('phones.added.whoseHint')}</p>
        <div className="mt-2 flex flex-col gap-3 sm:flex-row">
          <Input
            id={inputId}
            value={name}
            maxLength={MAX_PHONE_NAME_CHARS}
            autoComplete="off"
            placeholder={t('phones.added.placeholder')}
            className="h-auto min-h-14 flex-1 px-4 text-lg md:text-lg"
            onChange={(event) => {
              setName(event.target.value)
            }}
          />
          <Button
            type="submit"
            variant="secondary"
            className="h-auto min-h-14 gap-2 px-6 text-lg"
            disabled={name.trim() === '' || busy !== null}
          >
            <BusyIcon busy={busy === 'name'} className="size-5" />
            {t('phones.added.saveName')}
          </Button>
        </div>
      </form>

      <div className="flex w-full flex-col gap-3 sm:flex-row">
        <Button
          variant="secondary"
          className="h-auto min-h-16 flex-1 gap-2 text-xl"
          disabled={busy !== null}
          onClick={restartAddFlow}
        >
          <Icon name="add" className="size-6" />
          {t('phones.added.another')}
        </Button>
        <Button className="h-auto min-h-16 flex-1 gap-2 text-xl" disabled={busy !== null} onClick={closeAddFlow}>
          <Icon name="check" className="size-6" />
          {t('phones.added.done')}
        </Button>
      </div>
    </Message>
  )
}

/** "Someone else used this code": offer to remove the phone that used it. */
function ReusedStep({ phone }: { phone: Phone | null }) {
  const { t } = useTranslation()
  const [busy, setBusy] = useState(false)

  if (phone === null) {
    return (
      <Message icon="warning" tone="warning" title={t('phones.reused.title')} body={t('phones.reused.bodyNoPhone')}>
        <Button className="h-auto min-h-16 w-full max-w-md text-xl" onClick={closeAddFlow}>
          {t('phones.reused.ok')}
        </Button>
      </Message>
    )
  }

  const remove = () => {
    setBusy(true)
    void removePhone(phone).then((outcome) => {
      setBusy(false)
      if (outcome === 'failed') toast.error(t('phones.removeFailed', { name: phone.name }))
      if (outcome !== 'done') return
      toast.success(t('phones.removed', { name: phone.name }))
      closeAddFlow()
    })
  }

  return (
    <Message
      icon="warning"
      tone="warning"
      title={t('phones.reused.title')}
      body={t('phones.reused.body', { name: phone.name })}
    >
      <div className="flex w-full flex-col gap-3 sm:flex-row">
        <Button
          variant="destructive"
          className="h-auto min-h-16 flex-1 gap-2 text-xl whitespace-normal aria-busy:opacity-100"
          disabled={busy}
          aria-busy={busy || undefined}
          onClick={remove}
        >
          <BusyIcon busy={busy} name="remove" className="size-6" />
          {t('phones.reused.remove', { name: phone.name })}
        </Button>
        <Button variant="secondary" className="h-auto min-h-16 flex-1 text-xl" disabled={busy} onClick={closeAddFlow}>
          {t('phones.reused.keep')}
        </Button>
      </div>
    </Message>
  )
}

function Step({ flow }: { flow: AddFlow }) {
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
        <Message icon="phone" title={t('phones.flow.unavailableTitle')} body={t('phones.flow.unavailableBody')}>
          <Button className="h-auto min-h-16 w-full max-w-md text-xl" onClick={closeAddFlow}>
            {t('common.close')}
          </Button>
        </Message>
      )
    case 'who':
      return <WhoStep busy={flow.busy} failed={flow.failed} />
    case 'pin':
      return (
        <PinPad
          // A fresh pad whenever the kind of question changes.
          key={flow.mode}
          mode={flow.mode}
          busy={flow.busy}
          problem={flow.problem}
          retryAt={flow.retryAt}
          onPin={(pin) => {
            void submitPin(pin)
          }}
        />
      )
    case 'pin_unknown':
      return (
        <Message icon="warning" tone="warning" title={t('phones.pinUnknown.title')} body={t('phones.pinUnknown.body')}>
          <Button className="h-auto min-h-16 w-full max-w-md text-xl" onClick={restartAddFlow}>
            {t('phones.pinUnknown.back')}
          </Button>
        </Message>
      )
    case 'code':
      return <CodeStep grant={flow.grant} window={flow.window} />
    case 'closed':
      return (
        <Message icon="clock" title={t('phones.closed.title')} body={t('phones.closed.body')}>
          <Button
            className="h-auto min-h-16 w-full max-w-md gap-2 text-xl"
            onClick={() => {
              void showCodeAgain()
            }}
          >
            <Icon name="retry" className="size-6" />
            {t('phones.closed.again')}
          </Button>
        </Message>
      )
    case 'added':
      return <AddedStep key={phoneKey(flow.phone)} phone={flow.phone} />
    case 'reused':
      return <ReusedStep phone={flow.phone} />
  }
}

function phoneKey(phone: Phone): string {
  return phone.id
}

/**
 * Which step is on screen, for moving the focus to its heading. Changes
 * only when the step does (a code that rotates is still the same step).
 * null: no heading to go to; the PIN pad takes the focus itself, and
 * "One moment…" is said by its own status line.
 */
function focusKey(flow: AddFlow | null): string | null {
  if (flow === null) return null
  switch (flow.step) {
    case 'loading':
    case 'pin':
      return null
    case 'added':
      return `added:${phoneKey(flow.phone)}`
    default:
      return flow.step
  }
}

/**
 * The "Add a phone" screen: who it is for, the settings PIN, the code to
 * scan, and what happened. Full screen, readable from arm's length. It is
 * always mounted, so the home's warnings show even with settings closed.
 * Leaving it (any way) makes the code stop working. Brings the PIN prompt
 * for renaming and removing phones along.
 */
export function AddPhoneFlow() {
  const { t } = useTranslation()
  const flow = usePhonesStore((state) => state.flow)
  const stepArea = useRef<HTMLDivElement>(null)
  useStepFocus(stepArea, focusKey(flow))
  const canGoBack =
    flow !== null && (flow.step === 'pin' || flow.step === 'pin_unknown' || flow.step === 'code' || flow.step === 'closed')

  return (
    <>
      <Dialog
        open={flow !== null}
        onOpenChange={(open) => {
          if (!open) closeAddFlow()
        }}
      >
        <DialogContent
          showCloseButton={false}
          // Solid, also in see-through themes: nothing behind may show through the code.
          // Clear of the notch, the rounded corners and the home bar on a phone.
          className="top-0 left-0 flex h-dvh w-screen max-w-none translate-x-0 translate-y-0 flex-col gap-0 rounded-none bg-background p-0 pr-[env(safe-area-inset-right)] pl-[env(safe-area-inset-left)] text-foreground ring-0 sm:max-w-none"
        >
          <header className="grid grid-cols-[1fr_auto_1fr] items-center gap-2 border-b border-border p-3 pt-[max(0.75rem,env(safe-area-inset-top))]">
            <div className="flex justify-start">
              {canGoBack && (
                <Button
                  variant="ghost"
                  className="h-auto min-h-14 gap-2 rounded-xl px-3 text-lg sm:px-4"
                  aria-label={t('phones.flow.back')}
                  onClick={restartAddFlow}
                >
                  <Icon name="move_earlier" className="size-6" />
                  <span className="max-sm:hidden">{t('phones.flow.back')}</span>
                </Button>
              )}
            </div>
            <DialogTitle className="truncate text-center text-2xl">{t('phones.flow.title')}</DialogTitle>
            <DialogDescription className="sr-only">{t('phones.description')}</DialogDescription>
            <div className="flex justify-end">
              <Button variant="ghost" className="size-14 rounded-xl" aria-label={t('common.close')} onClick={closeAddFlow}>
                <Icon name="close" className="size-7" />
              </Button>
            </div>
          </header>
          {/* Tighter on a short, wide screen (a wall tablet in landscape), so each step fits without scrolling. */}
          <div className="flex flex-1 flex-col overflow-y-auto p-4 pb-[max(1rem,env(safe-area-inset-bottom))] sm:p-8 sm:pb-[max(2rem,env(safe-area-inset-bottom))] short-wide:pt-4 short-wide:pb-[max(1rem,env(safe-area-inset-bottom))]">
            <div ref={stepArea} className="my-auto">
              {flow !== null && <Step flow={flow} />}
            </div>
          </div>
        </DialogContent>
      </Dialog>
      {/* Mounted with this screen, which is always mounted: notices can ask for the PIN too. */}
      <PinPrompt />
    </>
  )
}
