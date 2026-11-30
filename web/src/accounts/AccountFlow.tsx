import { useEffect, useId, useRef, useState, type CSSProperties, type ReactNode, type SubmitEvent } from 'react'
import { useTranslation } from 'react-i18next'

import type { AccountStep, FoundThing, LocalizedText } from '@/api/generated'
import {
  addThings,
  closeFlow,
  retryFlow,
  setFlowVisible,
  skipAnswer,
  submitAnswer,
  useAccountsStore,
  type AccountFlow,
} from '@/accounts/accounts-store'
import type { RetryableProblem } from '@/accounts/api'
import {
  allSelected,
  canRetry,
  canSendAnswer,
  chosenThings,
  defaultSelection,
  formatCountdown,
  foundIcon,
  localized,
  secondsLeft,
  selectableIds,
  toggleSelected,
  type FlowProblem,
  type FlowStep,
} from '@/accounts/logic'
import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { requestAdd } from '@/editor/editor-store'
import { useNow } from '@/lib/use-now'
import { useStepFocus } from '@/lib/use-step-focus'
import { cn } from '@/lib/utils'
import { QrCode } from '@/phones/QrCode'

type Say = (text: LocalizedText) => string

/** Text the app supplied, in the screen's language. */
function useSay(): Say {
  const { i18n } = useTranslation()
  const language = i18n.resolvedLanguage ?? i18n.language
  return (text) => localized(text, language)
}

interface VisibleArea {
  readonly top: number
  readonly height: number
}

function readVisibleArea(): VisibleArea {
  const viewport = window.visualViewport
  return viewport === null
    ? { top: 0, height: window.innerHeight }
    : { top: viewport.offsetTop, height: viewport.height }
}

/**
 * The part of the screen that can really be seen: an on-screen keyboard
 * takes its share away. The sign-in stays inside it, so what is being
 * typed and the button under it are never behind the keyboard.
 */
function useVisibleArea(): VisibleArea {
  const [area, setArea] = useState(readVisibleArea)
  useEffect(() => {
    const update = () => {
      setArea((previous) => {
        const next = readVisibleArea()
        return previous.top === next.top && previous.height === next.height ? previous : next
      })
    }
    const viewport = window.visualViewport
    window.addEventListener('resize', update)
    viewport?.addEventListener('resize', update)
    viewport?.addEventListener('scroll', update)
    return () => {
      window.removeEventListener('resize', update)
      viewport?.removeEventListener('resize', update)
      viewport?.removeEventListener('scroll', update)
    }
  }, [])
  return area
}

/** The app's numbered instructions. */
function HelpSteps({ help, say }: { help: readonly LocalizedText[]; say: Say }) {
  const { t } = useTranslation()
  if (help.length === 0) return null
  return (
    <ol aria-label={t('accounts.steps')} className="flex flex-col gap-4">
      {help.map((line, index) => (
        // The app's instructions have no ids; their order is their identity.
        <li key={index} className="flex items-start gap-4">
          <span
            aria-hidden
            className="flex size-10 shrink-0 items-center justify-center rounded-full bg-secondary text-lg font-semibold text-secondary-foreground tabular-nums"
          >
            {index + 1}
          </span>
          <span className="pt-1 text-lg text-pretty sm:text-xl">{say(line)}</span>
        </li>
      ))}
    </ol>
  )
}

function Body({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn('min-h-0 flex-1 overflow-y-auto px-5 pb-6 sm:px-6', className)}>{children}</div>
}

function Footer({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn('flex shrink-0 flex-col gap-3 border-t border-border p-5 sm:p-6', className)}>{children}</div>
}

function Problem({ id, children }: { id?: string; children: ReactNode }) {
  return (
    <p id={id} role="alert" className="flex items-start gap-2 text-lg text-pretty text-destructive">
      <Icon name="warning" className="mt-1 size-5 shrink-0" />
      {children}
    </p>
  )
}

/** Why what was sent did not get through; sending it again may work. */
function useUnsentText(): (problem: RetryableProblem) => string {
  const { t } = useTranslation()
  return (problem) => (problem === 'busy' ? t('accounts.busy') : t('accounts.unsent'))
}

/** Something to type, with the app's instructions above it. */
function AskStep({
  step,
  busy,
  unsent,
  say,
}: {
  step: Extract<AccountStep, { step: 'ask' }>
  busy: boolean
  unsent: RetryableProblem | null
  say: Say
}) {
  const { t } = useTranslation()
  const unsentText = useUnsentText()
  const inputId = useId()
  const problemId = useId()
  const [value, setValue] = useState('')
  const [shown, setShown] = useState(false)
  const { input, error } = step
  const canSend = canSendAnswer(value, input.max_chars) && !busy
  const problem = unsent !== null ? unsentText(unsent) : error === undefined ? null : t(`accounts.failure.${error}`)

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (canSend) void submitAnswer(value)
  }

  return (
    <form onSubmit={submit} className="flex min-h-0 flex-1 flex-col">
      <Body>
        <HelpSteps help={step.help} say={say} />
      </Body>
      <Footer>
        <label htmlFor={inputId} className="text-base font-medium text-muted-foreground">
          {say(input.label)}
        </label>
        <div className="flex flex-col gap-3 sm:flex-row">
          <div className="relative min-w-0 flex-1">
            <Input
              id={inputId}
              type={input.kind === 'secret' && !shown ? 'password' : 'text'}
              value={value}
              maxLength={input.max_chars}
              autoComplete="off"
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              enterKeyHint="go"
              aria-invalid={error !== undefined && unsent === null}
              aria-describedby={problem === null ? undefined : problemId}
              className={cn(
                'h-16 px-4 text-2xl md:text-2xl',
                input.kind === 'code' && 'font-mono tracking-[0.2em]',
                input.kind === 'secret' && 'pr-18',
              )}
              onChange={(event) => {
                setValue(event.target.value)
              }}
            />
            {input.kind === 'secret' && (
              <Button
                type="button"
                variant="ghost"
                className="absolute top-1 right-1 size-14 rounded-lg"
                aria-label={shown ? t('accounts.hideTyped') : t('accounts.showTyped')}
                aria-pressed={shown}
                onClick={() => {
                  setShown(!shown)
                }}
              >
                <Icon name="watch_only" className={cn('size-6', !shown && 'text-muted-foreground')} />
              </Button>
            )}
          </div>
          <Button type="submit" className="h-auto min-h-16 shrink-0 gap-2 px-8 text-xl" disabled={!canSend}>
            <BusyIcon busy={busy} className="size-6" />
            {t('accounts.continue')}
          </Button>
        </div>
        {problem !== null && <Problem id={problemId}>{problem}</Problem>}
        {input.skip !== undefined && (
          <Button
            type="button"
            variant="secondary"
            className="h-auto min-h-14 w-full text-lg sm:w-auto sm:self-start"
            disabled={busy}
            onClick={() => {
              void skipAnswer()
            }}
          >
            {say(input.skip)}
          </Button>
        )}
      </Footer>
    </form>
  )
}

/** A code to scan with the app, with the app's instructions next to it. */
function ScanStep({ step, say }: { step: Extract<AccountStep, { step: 'scan' }>; say: Say }) {
  const { t } = useTranslation()
  const now = useNow('second')
  const left = secondsLeft(step.expires_at, now)
  return (
    <Body>
      <div className="flex flex-col items-center gap-6 sm:flex-row sm:items-start sm:gap-8">
        <QrCode
          matrix={step.qr}
          label={t('accounts.scan.code')}
          fallback={t('accounts.scan.broken')}
          className="w-[min(100%,20rem)] shrink-0 sm:w-[min(40vmin,22rem)]"
        />
        <div className="flex min-w-0 flex-1 flex-col gap-5 self-stretch">
          <HelpSteps help={step.help} say={say} />
          <div className="flex flex-col gap-1 text-muted-foreground">
            <p role="status" className="flex items-center gap-2 text-base">
              <BusyIcon busy className="size-5" />
              {t('accounts.scan.waiting')}
            </p>
            {left !== null && left > 0 && (
              <p className="text-sm tabular-nums">{t('accounts.scan.timeLeft', { time: formatCountdown(left) })}</p>
            )}
          </div>
        </div>
      </div>
    </Body>
  )
}

/** Calm progress: the title above says what is happening. */
function WaitingStep({ hint }: { hint?: string }) {
  return (
    <Body className="flex flex-col items-center justify-center gap-4 py-10 text-center">
      <BusyIcon busy className="size-12 text-muted-foreground" />
      {hint !== undefined && <p className="text-lg text-muted-foreground">{hint}</p>}
    </Body>
  )
}

/** What the app knows about: the person chooses what to add. */
function ReviewStep({
  found,
  busy,
  unsent,
}: {
  found: readonly FoundThing[]
  busy: boolean
  unsent: RetryableProblem | null
}) {
  const { t } = useTranslation()
  const unsentText = useUnsentText()
  const [selection, setSelection] = useState(() => defaultSelection(found))
  const chosen = chosenThings(found, selection)
  const everything = allSelected(found, selection)
  const anyReady = selectableIds(found).length > 0
  const addLabel =
    chosen.length === 0
      ? t('accounts.review.addNone')
      : chosen.length === 1
        ? t('accounts.review.addOne')
        : t('accounts.review.addMany', { n: chosen.length })

  return (
    <>
      <Body>
        {anyReady ? (
          <div className="flex justify-end pb-2">
            <Button
              variant="ghost"
              className="h-auto min-h-14 px-4 text-lg"
              disabled={busy}
              onClick={() => {
                setSelection(everything ? new Set<string>() : defaultSelection(found))
              }}
            >
              {everything ? t('accounts.review.selectNone') : t('accounts.review.selectAll')}
            </Button>
          </div>
        ) : (
          <p className="pb-4 text-lg text-muted-foreground">{t('accounts.review.nothingReady')}</p>
        )}
        <ul className="flex flex-col gap-2">
          {found.map((thing) => {
            const ready = thing.status === 'ready'
            const checked = ready && selection.has(thing.id)
            const row = (
              <>
                <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-muted text-muted-foreground">
                  <Icon name={foundIcon(thing.kind)} className="size-6" />
                </span>
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className={cn('text-lg font-medium', !ready && 'text-muted-foreground')}>{thing.name}</span>
                  <span className="text-base text-pretty text-muted-foreground">{t(`accounts.status.${thing.status}`)}</span>
                </span>
              </>
            )
            return (
              <li key={thing.id}>
                {ready ? (
                  <button
                    type="button"
                    role="checkbox"
                    aria-checked={checked}
                    disabled={busy}
                    className={cn(
                      'flex min-h-16 w-full items-center gap-4 rounded-xl border p-3 text-left transition-colors outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring disabled:opacity-60',
                      checked ? 'border-primary bg-primary/10' : 'border-border',
                    )}
                    onClick={() => {
                      setSelection(toggleSelected(selection, thing.id))
                    }}
                  >
                    {row}
                    <span
                      aria-hidden
                      className={cn(
                        'flex size-9 shrink-0 items-center justify-center rounded-lg border-2',
                        checked ? 'border-primary bg-primary text-primary-foreground' : 'border-muted-foreground/60',
                      )}
                    >
                      {checked && <Icon name="check" className="size-6" />}
                    </span>
                  </button>
                ) : (
                  <div className="flex min-h-16 w-full items-center gap-4 rounded-xl border border-dashed border-border p-3">
                    {row}
                  </div>
                )}
              </li>
            )
          })}
        </ul>
      </Body>
      <Footer>
        {unsent !== null && <Problem>{unsentText(unsent)}</Problem>}
        <Button
          className="h-auto min-h-16 w-full gap-2 text-xl"
          disabled={chosen.length === 0 || busy}
          onClick={() => {
            void addThings(chosen)
          }}
        >
          <BusyIcon busy={busy} name="add" className="size-6" />
          {addLabel}
        </Button>
      </Footer>
    </>
  )
}

function DoneStep({ added, placeOnScreen }: { added: number; placeOnScreen: boolean }) {
  const { t } = useTranslation()
  if (!placeOnScreen) {
    // The first run makes the screen itself, a step later.
    return (
      <>
        <Body className="flex flex-col items-center justify-center gap-5 py-8 text-center">
          <span className="flex size-20 items-center justify-center rounded-3xl bg-primary/10 text-primary">
            <Icon name="success" className="size-10" />
          </span>
        </Body>
        <Footer>
          <Button className="h-auto min-h-16 w-full text-xl" onClick={closeFlow}>
            {t('accounts.done.continue')}
          </Button>
        </Footer>
      </>
    )
  }
  return (
    <>
      <Body className="flex flex-col items-center justify-center gap-5 py-8 text-center">
        <span className="flex size-20 items-center justify-center rounded-3xl bg-primary/10 text-primary">
          <Icon name="success" className="size-10" />
        </span>
        {added > 0 && (
          <p className="max-w-md text-xl text-pretty text-muted-foreground">
            {t('accounts.done.next', { edit: t('editor.edit'), add: t('editor.add') })}
          </p>
        )}
      </Body>
      <Footer>
        {added > 0 && (
          <Button
            className="h-auto min-h-16 w-full gap-2 text-xl"
            onClick={() => {
              // The screen starts arranging with "Add" open; settings close.
              requestAdd()
              closeFlow()
            }}
          >
            <Icon name="add" className="size-6" />
            {t('accounts.done.place')}
          </Button>
        )}
        <Button
          variant={added > 0 ? 'secondary' : 'default'}
          className="h-auto min-h-16 w-full text-xl"
          onClick={closeFlow}
        >
          {t('accounts.done.close')}
        </Button>
      </Footer>
    </>
  )
}

function FailedStep({ reason }: { reason: FlowProblem }) {
  const { t } = useTranslation()
  // A fresh sign-in cannot help someone who may not do this, nor an app that is not offered.
  const retry = canRetry(reason)
  return (
    <>
      <Body className="flex flex-col items-center justify-center gap-5 py-8 text-center">
        <span className="flex size-20 items-center justify-center rounded-3xl bg-muted text-muted-foreground">
          <Icon name="warning" className="size-10" />
        </span>
        <p role="alert" className="max-w-md text-xl text-pretty">
          {t(`accounts.failure.${reason}`)}
        </p>
      </Body>
      <Footer className="sm:flex-row">
        <Button variant="secondary" className="h-auto min-h-16 flex-1 text-xl" onClick={closeFlow}>
          {t('common.close')}
        </Button>
        {retry && (
          <Button
            className="h-auto min-h-16 flex-1 gap-2 text-xl"
            onClick={() => {
              void retryFlow()
            }}
          >
            <Icon name="retry" className="size-6" />
            {t('accounts.failed.retry')}
          </Button>
        )}
      </Footer>
    </>
  )
}

function useTitle(flow: AccountFlow, say: Say): string {
  const { t } = useTranslation()
  const { step } = flow
  switch (step.step) {
    case 'starting':
      return t('accounts.starting')
    case 'ask':
    case 'scan':
    case 'working':
      return say(step.title)
    case 'review':
      return t('accounts.review.title')
    case 'done':
      if (step.added === 0) return t('accounts.done.none')
      return step.added === 1 ? t('accounts.done.one') : t('accounts.done.many', { n: step.added })
    case 'failed':
      return t('accounts.failed.title')
  }
}

function StepView({ flow, say, placeOnScreen }: { flow: AccountFlow; say: Say; placeOnScreen: boolean }) {
  const { t } = useTranslation()
  const { step, busy, unsent } = flow
  switch (step.step) {
    case 'starting':
      return <WaitingStep />
    case 'ask':
      // A different question starts with an empty box; a refused answer keeps what was typed.
      return (
        <AskStep
          key={questionKey(step)}
          step={step}
          busy={busy}
          unsent={unsent}
          say={say}
        />
      )
    case 'scan':
      return <ScanStep step={step} say={say} />
    case 'working':
      return <WaitingStep hint={t('accounts.working.hint')} />
    case 'review':
      return <ReviewStep found={step.found} busy={busy} unsent={unsent} />
    case 'done':
      return <DoneStep added={step.added} placeOnScreen={placeOnScreen} />
    case 'failed':
      return <FailedStep reason={step.reason} />
  }
}

/** Which question is asked: a refused answer comes back as the same one. */
function questionKey(step: Extract<AccountStep, { step: 'ask' }>): string {
  return `${step.input.kind}:${step.title.en}:${step.input.label.en}`
}

/** Changes when the step on screen does, to move the focus to its title. */
function focusKey(step: FlowStep): string {
  return step.step === 'ask' ? `ask:${questionKey(step)}` : step.step
}

type FlowStyle = CSSProperties & Record<'--flow-height', string>

function FlowDialog({ flow, placeOnScreen }: { flow: AccountFlow; placeOnScreen: boolean }) {
  const { t } = useTranslation()
  const say = useSay()
  const area = useVisibleArea()
  const title = useTitle(flow, say)
  const panel = useRef<HTMLDivElement>(null)
  // Each step says what it is: its title is where the focus goes.
  useStepFocus(panel, focusKey(flow.step))
  // Centred in what can be seen, and never taller than it.
  const style: FlowStyle = {
    '--flow-height': `${String(area.height)}px`,
    top: area.top + area.height / 2,
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) closeFlow()
      }}
    >
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        style={style}
        // `bg-background` under the popover colour: this dialog opens over the
        // settings, which must not show through a see-through theme.
        className="flex h-[var(--flow-height)] max-w-none flex-col gap-0 overflow-hidden rounded-none bg-background p-0 sm:h-auto sm:max-h-[calc(var(--flow-height)-2rem)] sm:min-h-[min(30rem,calc(var(--flow-height)-2rem))] sm:max-w-3xl sm:rounded-xl"
        // A stray touch next to the sign-in must not throw it away.
        onInteractOutside={(event) => {
          event.preventDefault()
        }}
      >
        {/* Full screen on a phone: clear of the notch, the rounded corners and the home bar. */}
        <div
          ref={panel}
          className="flex min-h-0 flex-1 flex-col bg-popover max-sm:pt-[env(safe-area-inset-top)] max-sm:pr-[env(safe-area-inset-right)] max-sm:pb-[env(safe-area-inset-bottom)] max-sm:pl-[env(safe-area-inset-left)]"
        >
          <div className="flex shrink-0 items-start gap-4 p-5 sm:p-6">
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              <p className="text-base font-medium text-muted-foreground">{flow.provider.name}</p>
              <DialogTitle
                data-step-heading
                tabIndex={-1}
                className="text-2xl leading-tight text-balance outline-none sm:text-3xl"
              >
                {title}
              </DialogTitle>
            </div>
            <Button
              variant="ghost"
              className="-mt-1 -mr-1 size-14 shrink-0 rounded-xl"
              aria-label={t('common.close')}
              onClick={closeFlow}
            >
              <Icon name="close" className="size-7" />
            </Button>
          </div>
          <StepView flow={flow} say={say} placeOnScreen={placeOnScreen} />
        </div>
      </DialogContent>
    </Dialog>
  )
}

/**
 * The sign-in to an app, as one large dialog driven by what the home says
 * to show next. Renders nothing while no sign-in is open. Once things were
 * added it offers to put them on a screen, unless `placeOnScreen` is false
 * (the first run, which makes the screen a step later).
 */
export function AccountFlowDialog({ placeOnScreen = true }: { placeOnScreen?: boolean } = {}) {
  const flow = useAccountsStore((state) => state.flow)

  // Only ask the home while someone can see the answer.
  useEffect(() => {
    const update = () => {
      setFlowVisible(document.visibilityState !== 'hidden')
    }
    update()
    document.addEventListener('visibilitychange', update)
    return () => {
      document.removeEventListener('visibilitychange', update)
      setFlowVisible(true)
    }
  }, [])

  return flow === null ? null : <FlowDialog flow={flow} placeOnScreen={placeOnScreen} />
}
