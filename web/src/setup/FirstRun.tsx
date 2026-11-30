import { createContext, useContext, useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { AccountFlowDialog } from '@/accounts/AccountFlow'
import { closeFlow, loadProviders, openFlow, useAccountsStore } from '@/accounts/accounts-store'
import { localized } from '@/accounts/logic'
import type { Dashboard } from '@/api/generated'
import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { startEditing, type SaveDashboard } from '@/editor/editor-store'
import type { HomeItem } from '@/editor/model'
import { setLanguage } from '@/i18n'
import { isLanguage, SUPPORTED_LANGUAGES } from '@/i18n/language'
import { useStepFocus } from '@/lib/use-step-focus'
import type { PinProblem } from '@/phones/phones-store'
import { chooseFirstPin, loadAway, loadPinStatus, usePhonesStore } from '@/phones/phones-store'
import { PinPad } from '@/phones/PinPad'
import { MAX_HOME_NAME_CHARS, stepNumber, thingCount, type SetupStep } from '@/setup/logic'
import {
  dismissFinishedHint,
  finishSetup,
  goBack,
  goNext,
  makeMyScreen,
  resume,
  saveName,
  useSetupStore,
  type SetupProblem,
} from '@/setup/setup-store'

export interface FirstRunProps {
  /** The home's screen as saved (pages may be none); null while it loads. */
  dashboard: Dashboard | null
  revision: string | null
  /** The home's things, as the editor sees them. */
  items: readonly HomeItem[]
  save: SaveDashboard
  /** "Look around with a sample home first"; absent where there is no sample home to offer. */
  onTrySample?: () => void
  /** Under the header of every step (the connection state). */
  banner?: ReactNode
}

const BannerContext = createContext<ReactNode>(null)

/** One step: what it is about, what to do, and the way on. */
function StepFrame({
  step,
  title,
  body,
  children,
  footer,
}: {
  step: SetupStep
  title: string
  body?: ReactNode
  children?: ReactNode
  footer: ReactNode
}) {
  const { t } = useTranslation()
  const banner = useContext(BannerContext)
  const progressId = useId()
  const { number, of } = stepNumber(step)
  return (
    <div className="flex h-dvh w-full flex-col overflow-hidden bg-background pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] text-foreground">
      {/* On a short, wide screen (a wall tablet in landscape) everything is a little tighter and the
          buttons share one row, so a step fits without scrolling. */}
      <header className="flex min-h-20 shrink-0 items-center gap-3 px-4 py-3 md:px-8 short-wide:min-h-16 short-wide:py-2">
        {step === 'welcome' ? (
          <span className="text-2xl font-semibold tracking-tight">{t('app.name')}</span>
        ) : (
          <>
            <Button variant="ghost" className="h-auto min-h-14 gap-2 px-4 text-lg" onClick={goBack}>
              <Icon name="move_earlier" className="size-6" />
              {t('firstRun.back')}
            </Button>
            <span className="flex-1" />
            <span id={progressId} className="text-base font-medium text-muted-foreground tabular-nums">
              {t('firstRun.progress', { number, of })}
            </span>
          </>
        )}
      </header>
      {banner}
      <main className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 md:px-8">
        <div className="mx-auto flex w-full max-w-2xl animate-in flex-col gap-8 py-6 duration-500 fade-in md:py-10 short-wide:max-w-4xl short-wide:gap-4 short-wide:py-4">
          <div className="flex flex-col gap-3">
            {/* Where the focus goes on each step: a screen reader says the step and "Step 2 of 5". */}
            <h1
              data-step-heading
              tabIndex={-1}
              aria-describedby={step === 'welcome' ? undefined : progressId}
              className="text-3xl leading-tight font-semibold tracking-tight text-balance outline-none md:text-4xl short-wide:text-3xl"
            >
              {title}
            </h1>
            {body !== undefined && <p className="text-xl text-pretty text-muted-foreground short-wide:text-lg">{body}</p>}
          </div>
          {children}
        </div>
      </main>
      <footer className="shrink-0 border-t border-border px-4 py-4 md:px-8 short-wide:py-3">
        <div className="mx-auto flex w-full max-w-2xl flex-col gap-3 short-wide:max-w-4xl short-wide:flex-row short-wide:items-center">
          {footer}
        </div>
      </footer>
    </div>
  )
}

function Problem({ problem }: { problem: SetupProblem | null }) {
  const { t } = useTranslation()
  return (
    <p role="alert" className="min-h-7 text-lg font-medium text-destructive">
      {problem === null ? null : t(`firstRun.problem.${problem}`)}
    </p>
  )
}

function PrimaryButton({
  busy = false,
  disabled = false,
  icon,
  onClick,
  children,
}: {
  busy?: boolean
  disabled?: boolean
  icon?: 'move_later' | 'check' | 'home'
  onClick: () => void
  children: ReactNode
}) {
  return (
    <Button
      className="h-auto min-h-16 w-full gap-3 text-xl aria-busy:opacity-100"
      disabled={busy || disabled}
      aria-busy={busy || undefined}
      onClick={onClick}
    >
      {children}
      <BusyIcon busy={busy} name={icon} className="size-6" />
    </Button>
  )
}

function SecondaryButton({ disabled = false, onClick, children }: { disabled?: boolean; onClick: () => void; children: ReactNode }) {
  return (
    <Button variant="secondary" className="h-auto min-h-16 w-full text-xl" disabled={disabled} onClick={onClick}>
      {children}
    </Button>
  )
}

function WelcomeStep({ onTrySample }: { onTrySample?: () => void }) {
  const { t, i18n } = useTranslation()
  const current = i18n.resolvedLanguage ?? i18n.language
  const language = isLanguage(current) ? current : 'en'
  return (
    <StepFrame
      step="welcome"
      title={t('firstRun.welcome.title')}
      body={t('firstRun.welcome.body')}
      footer={
        <>
          <PrimaryButton icon="move_later" onClick={goNext}>
            {t('firstRun.welcome.start')}
          </PrimaryButton>
          {onTrySample !== undefined && <SecondaryButton onClick={onTrySample}>{t('firstRun.welcome.sample')}</SecondaryButton>}
        </>
      }
    >
      <div className="flex flex-col gap-3">
        <h2 className="flex items-center gap-2 text-lg font-medium text-muted-foreground">
          <Icon name="language" className="size-5" />
          {t('display.language')}
        </h2>
        <div role="group" aria-label={t('display.language')} className="grid grid-cols-2 gap-3">
          {SUPPORTED_LANGUAGES.map((value) => (
            <Button
              key={value}
              variant={value === language ? 'default' : 'secondary'}
              aria-pressed={value === language}
              className="h-auto min-h-16 gap-2 text-xl"
              onClick={() => {
                setLanguage(value)
              }}
            >
              {value === language && <Icon name="check" className="size-6" />}
              {t(`language.${value}`)}
            </Button>
          ))}
        </div>
      </div>
    </StepFrame>
  )
}

function NameStep() {
  const { t } = useTranslation()
  const home = useSetupStore((state) => state.home)
  const busy = useSetupStore((state) => state.busy)
  const problem = useSetupStore((state) => state.problem)
  const [name, setName] = useState(() => home?.name ?? t('firstRun.name.default'))
  const inputId = useId()
  const submit = () => {
    void saveName(name)
  }
  return (
    <StepFrame
      step="name"
      title={t('firstRun.name.title')}
      body={t('firstRun.name.body')}
      footer={
        <PrimaryButton busy={busy} disabled={name.trim() === ''} icon="move_later" onClick={submit}>
          {t('firstRun.next')}
        </PrimaryButton>
      }
    >
      <form
        className="flex flex-col gap-3"
        onSubmit={(event) => {
          event.preventDefault()
          submit()
        }}
      >
        <label htmlFor={inputId} className="text-lg font-medium text-muted-foreground">
          {t('firstRun.name.label')}
        </label>
        <Input
          id={inputId}
          value={name}
          maxLength={MAX_HOME_NAME_CHARS * 2}
          autoComplete="off"
          enterKeyHint="next"
          aria-invalid={problem === 'invalid_name' || undefined}
          className="h-auto min-h-16 rounded-xl px-4 text-2xl md:text-2xl"
          onChange={(event) => {
            setName(event.target.value)
          }}
        />
        <Problem problem={problem} />
      </form>
    </StepFrame>
  )
}

function pinProblemOf(problem: string): PinProblem {
  switch (problem) {
    case 'pin_locked':
      return 'locked'
    case 'pin_invalid':
      return 'invalid'
    default:
      return 'failed'
  }
}

function PinStep() {
  const { t } = useTranslation()
  const pinSet = usePhonesStore((state) => state.pinSet)
  const pinUnknown = usePhonesStore((state) => state.pinUnknown)
  const setupProblem = useSetupStore((state) => state.problem)
  const [known, setKnown] = useState<boolean | null>(null)
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<PinProblem | null>(null)
  const [retryAt, setRetryAt] = useState<string | null>(null)

  useEffect(() => {
    let live = true
    void loadPinStatus().then((ok) => {
      if (live) setKnown(ok)
    })
    return () => {
      live = false
    }
  }, [])

  const chosen = pinSet || pinUnknown
  return (
    <StepFrame
      step="pin"
      title={chosen ? t('firstRun.pin.chosenTitle') : t('firstRun.pin.title')}
      body={chosen ? t('firstRun.pin.chosenBody') : t('firstRun.pin.body')}
      footer={
        chosen ? (
          <PrimaryButton icon="move_later" onClick={goNext}>
            {t('firstRun.next')}
          </PrimaryButton>
        ) : (
          // Not skippable: a home handed over without a PIN lets anyone at the panel add themselves later.
          <p className="w-full text-center text-base text-muted-foreground">{t('firstRun.pin.required')}</p>
        )
      }
    >
      {setupProblem === 'pin_not_set' && !chosen && <Problem problem={setupProblem} />}
      {known === false && !chosen && (
        <div className="flex flex-col gap-3">
          <Problem problem="failed" />
          <SecondaryButton
            onClick={() => {
              void loadPinStatus().then(setKnown)
            }}
          >
            {t('firstRun.retry')}
          </SecondaryButton>
        </div>
      )}
      {known === null && !chosen && (
        <div role="status" className="flex justify-center py-8">
          <BusyIcon busy className="size-10 text-muted-foreground" />
        </div>
      )}
      {known === true && !chosen && (
        <PinPad
          mode="choose"
          busy={busy}
          problem={problem}
          retryAt={retryAt}
          onPin={(pin) => {
            setBusy(true)
            setProblem(null)
            void chooseFirstPin(pin).then((result) => {
              setBusy(false)
              if (result.ok || result.problem === 'pin_wrong' || result.problem === 'pin_unknown') {
                // Chosen (here, or meanwhile elsewhere): the home has a PIN.
                if (result.ok) goNext()
                return
              }
              setProblem(pinProblemOf(result.problem))
              setRetryAt(result.retryAt ?? null)
            })
          }}
        />
      )}
    </StepFrame>
  )
}

function ThingsStep({ items }: { items: readonly HomeItem[] }) {
  const { t, i18n } = useTranslation()
  const providers = useAccountsStore((state) => state.providers)
  const language = i18n.resolvedLanguage ?? i18n.language
  const count = thingCount(items)

  useEffect(() => {
    void loadProviders()
    // Leaving this step leaves a sign-in too.
    return closeFlow
  }, [])

  const countLine = count === 0 ? null : count === 1 ? t('firstRun.things.countOne') : t('firstRun.things.countMany', { n: count })
  return (
    <StepFrame
      step="things"
      title={t('firstRun.things.title')}
      body={providers.length > 0 ? t('firstRun.things.body') : t('firstRun.things.later')}
      footer={
        count > 0 || providers.length === 0 ? (
          <PrimaryButton icon="move_later" onClick={goNext}>
            {t('firstRun.next')}
          </PrimaryButton>
        ) : (
          <SecondaryButton onClick={goNext}>{t('firstRun.things.skip')}</SecondaryButton>
        )
      }
    >
      {providers.length > 0 && (
        <ul className="flex flex-col gap-3">
          {providers.map((provider) => (
            <li key={provider.id}>
              <Button
                variant="secondary"
                className="h-auto min-h-20 w-full justify-start gap-4 px-5 py-4 text-left whitespace-normal"
                aria-label={t('accounts.connect', { name: provider.name })}
                onClick={() => {
                  void openFlow(provider)
                }}
              >
                <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-background text-muted-foreground">
                  <Icon name="phone" className="size-6" />
                </span>
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="text-xl font-medium">{provider.name}</span>
                  <span className="text-base font-normal text-pretty text-muted-foreground">
                    {localized(provider.summary, language)}
                  </span>
                </span>
                <Icon name="add" className="size-6 text-muted-foreground" />
              </Button>
            </li>
          ))}
        </ul>
      )}
      {countLine !== null && (
        <p role="status" className="flex items-center gap-3 text-xl font-medium">
          <Icon name="success" className="size-7 text-primary" />
          {countLine}
        </p>
      )}
      {providers.length > 0 && <p className="text-lg text-muted-foreground">{t('firstRun.things.alsoLater')}</p>}
      <AccountFlowDialog placeOnScreen={false} />
    </StepFrame>
  )
}

function ScreenStep({
  dashboard,
  revision,
  items,
  save,
}: Pick<FirstRunProps, 'revision' | 'items' | 'save'> & { dashboard: Dashboard }) {
  const { t } = useTranslation()
  const busy = useSetupStore((state) => state.busy)
  const problem = useSetupStore((state) => state.problem)
  const pages = dashboard.pages.length
  const titles = { home: t('firstRun.screen.home'), other: t('firstRun.screen.other') }
  const make = () => {
    void makeMyScreen(dashboard, revision, items, titles, save)
  }

  if (pages > 0) {
    return (
      <StepFrame
        step="screen"
        title={t('firstRun.screen.readyTitle')}
        body={pages === 1 ? t('firstRun.screen.readyOne') : t('firstRun.screen.readyMany', { n: pages })}
        footer={
          <>
            <PrimaryButton busy={busy} icon="check" onClick={() => void finishSetup()}>
              {t('firstRun.screen.keep')}
            </PrimaryButton>
            <SecondaryButton disabled={busy} onClick={make}>
              {t('firstRun.screen.again')}
            </SecondaryButton>
          </>
        }
      >
        <Problem problem={problem} />
      </StepFrame>
    )
  }
  return (
    <StepFrame
      step="screen"
      title={t('firstRun.screen.title')}
      body={thingCount(items) > 0 ? t('firstRun.screen.body') : t('firstRun.screen.nothing')}
      footer={
        <>
          <PrimaryButton busy={busy} icon="check" onClick={make}>
            {t('firstRun.screen.make')}
          </PrimaryButton>
          <SecondaryButton
            disabled={busy}
            onClick={() => {
              void finishSetup().then((done) => {
                // Straight into arranging, as asked.
                if (done) startEditing(dashboard, revision)
              })
            }}
          >
            {t('firstRun.screen.myself')}
          </SecondaryButton>
        </>
      }
    >
      <Problem problem={problem} />
    </StepFrame>
  )
}

function Waiting() {
  const { t } = useTranslation()
  return (
    <div role="status" className="flex h-dvh w-full flex-col items-center justify-center gap-5 bg-background px-4 text-center text-foreground">
      <BusyIcon busy className="size-11 text-muted-foreground" />
      <p className="text-xl text-muted-foreground">{t('connection.waitingTitle')}</p>
    </div>
  )
}

/**
 * The first run: shown instead of the everyday screen while the home is
 * not set up. Welcome and language, the home's name, the settings PIN (not
 * skippable), things from an app, the first screen; then the everyday
 * screen. Picks up where this screen left off (`resumeStep`).
 */
export function FirstRun({ dashboard, revision, items, save, onTrySample, banner }: FirstRunProps) {
  const home = useSetupStore((state) => state.home)
  const step = useSetupStore((state) => state.step)
  const resumed = useSetupStore((state) => state.resumed)
  const pinSet = usePhonesStore((state) => state.pinSet)
  const pinUnknown = usePhonesStore((state) => state.pinUnknown)
  const [pinKnown, setPinKnown] = useState<boolean | null>(null)

  useEffect(() => {
    if (resumed) return
    let live = true
    void loadPinStatus().then((ok) => {
      if (live) setPinKnown(ok)
    })
    return () => {
      live = false
    }
  }, [resumed])

  const pages = dashboard?.pages.length ?? null
  useEffect(() => {
    if (resumed || home === null || pages === null || pinKnown === null) return
    resume({ named: home.name !== undefined, pinChosen: pinKnown ? pinSet || pinUnknown : null, pages })
  }, [resumed, home, pages, pinKnown, pinSet, pinUnknown])

  // A new step (or a step that now says something else) takes the focus to its title.
  const area = useRef<HTMLDivElement>(null)
  const waiting = !resumed || dashboard === null
  let focusKey: string | null = waiting ? null : step
  if (!waiting && step === 'pin') focusKey = `pin:${String(pinSet || pinUnknown)}`
  if (!waiting && step === 'screen') focusKey = `screen:${String(pages !== null && pages > 0)}`
  useStepFocus(area, focusKey)

  let view: ReactNode
  if (waiting) view = <Waiting />
  else if (step === 'welcome') view = <WelcomeStep onTrySample={onTrySample} />
  else if (step === 'name') view = <NameStep />
  else if (step === 'pin') view = <PinStep />
  else if (step === 'things') view = <ThingsStep items={items} />
  else view = <ScreenStep dashboard={dashboard} revision={revision} items={items} save={save} />
  return (
    <BannerContext value={banner}>
      <div ref={area} className="contents">
        {view}
      </div>
    </BannerContext>
  )
}

/**
 * On the everyday screen, once: where the settings are, and, when this
 * home can be used away from home (on by default), a plain sentence saying
 * so and where to turn it off (away-from-home.md, section 2: told, not
 * asked).
 */
export function FinishedHint() {
  const { t } = useTranslation()
  const justFinished = useSetupStore((state) => state.justFinished)
  const away = usePhonesStore((state) => state.away)
  useEffect(() => {
    if (justFinished) void loadAway()
  }, [justFinished])
  if (!justFinished) return null
  return (
    <div role="status" className="animate-in px-4 pb-3 duration-300 fade-in slide-in-from-top-2 md:px-6">
      <div className="flex min-h-16 flex-wrap items-center gap-x-4 gap-y-3 rounded-2xl border border-border bg-card px-4 py-3 text-card-foreground">
        <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-primary/10 text-primary">
          <Icon name="settings" className="size-6" />
        </span>
        <div className="flex min-w-48 flex-1 flex-col gap-2">
          <p className="text-lg leading-snug font-medium text-balance">{t('firstRun.done.hint')}</p>
          {away?.offered === true && away.on && (
            <p className="text-base leading-snug text-pretty text-muted-foreground">{t('firstRun.done.away')}</p>
          )}
        </div>
        <Button variant="secondary" className="h-auto min-h-14 px-6 text-lg" onClick={dismissFinishedHint}>
          {t('firstRun.done.ok')}
        </Button>
      </div>
    </div>
  )
}
