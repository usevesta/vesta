import { useEffect, useId, useRef, useState, type SubmitEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { DeviceSetting, DeviceSettings, LocalizedText, SettingChange } from '@/api/generated'
import { localized } from '@/accounts/logic'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { cn } from '@/lib/utils'
import { chooseFirstPin, loadPinStatus, usePhonesStore, type PinProblem } from '@/phones/phones-store'
import { PinPad } from '@/phones/PinPad'
import type { SettingsProblem, Thing } from '@/things/api'
import { pinStepAfter, type PinStep } from '@/things/settings'
import { changeSettings, loadSettings } from '@/things/things-store'

type Say = (text: LocalizedText) => string

/** Text the home supplied, in the screen's language. */
function useSay(): Say {
  const { i18n } = useTranslation()
  const language = i18n.resolvedLanguage ?? i18n.language
  return (text) => localized(text, language)
}

/**
 * What the change dialog shows. What was typed for a secret lives only
 * here, in memory, until it is sent once with the PIN; nothing is stored.
 */
type Step =
  | { readonly step: 'secret'; readonly setting: DeviceSetting; readonly problem: SettingsProblem | null }
  | {
      readonly step: 'pin'
      readonly setting: DeviceSetting
      readonly changes: readonly SettingChange[]
      readonly pin: PinStep
      readonly busy: boolean
      /** A secret was typed: "Back" goes back to it. */
      readonly typed: boolean
    }
  | { readonly step: 'unknown' }
  | { readonly step: 'problem'; readonly setting: DeviceSetting; readonly problem: SettingsProblem; readonly typed: boolean }

/**
 * The pad a change starts with: choosing the home's first PIN when the
 * home is known to have none, else asking for it (the home says otherwise
 * if it must).
 */
function freshPin(noPinYet: boolean): PinStep {
  return { mode: noPinYet ? 'choose' : 'enter', problem: null, retryAt: null }
}

/** One setting: its words, its value, and what can be done with it. */
function SettingRow({
  setting,
  say,
  pin,
  onChange,
}: {
  setting: DeviceSetting
  say: Say
  /** The pad a change starts with. */
  pin: PinStep
  onChange: (step: Step) => void
}) {
  const { t } = useTranslation()
  const labelId = useId()
  const { value } = setting
  const ask = (changes: SettingChange[]) => {
    onChange({ step: 'pin', setting, changes, pin, busy: false, typed: false })
  }
  return (
    <li className="flex flex-col gap-3 rounded-xl border border-border p-3">
      <div className="flex flex-col gap-1">
        <span id={labelId} className="text-lg font-medium text-pretty">
          {say(setting.label)}
        </span>
        {value.kind === 'switch' &&
          setting.help.map((line, index) => (
            // The home's words have no ids; their order is their identity.
            <p key={index} className="text-base text-pretty text-muted-foreground">
              {say(line)}
            </p>
          ))}
        {value.kind === 'secret' && (
          <p className="flex items-center gap-2 text-base text-muted-foreground">
            <Icon name={value.set ? 'check' : 'unknown'} className="size-5" />
            {value.set ? t('things.settings.added') : t('things.settings.notAdded')}
          </p>
        )}
      </div>
      {value.kind === 'switch' && (
        <div role="group" aria-labelledby={labelId} className="grid grid-cols-2 gap-2">
          {[true, false].map((on) => (
            <Button
              key={String(on)}
              type="button"
              variant={value.on === on ? 'default' : 'secondary'}
              aria-pressed={value.on === on}
              className="h-auto min-h-14 text-lg"
              onClick={() => {
                if (value.on !== on) ask([{ key: setting.key, to: { kind: 'switch', on } }])
              }}
            >
              {on ? t('things.settings.yes') : t('things.settings.no')}
            </Button>
          ))}
        </div>
      )}
      {value.kind === 'secret' && (
        <div className={cn('grid gap-2', value.set ? 'grid-cols-2' : 'grid-cols-1')}>
          <Button
            type="button"
            variant="secondary"
            className="h-auto min-h-14 text-lg"
            onClick={() => {
              onChange({ step: 'secret', setting, problem: null })
            }}
          >
            {value.set ? t('things.settings.change') : t('things.settings.add')}
          </Button>
          {value.set && (
            <Button
              type="button"
              variant="secondary"
              className="h-auto min-h-14 text-lg"
              onClick={() => {
                ask([{ key: setting.key, to: { kind: 'clear' } }])
              }}
            >
              {t('things.settings.remove')}
            </Button>
          )}
        </div>
      )}
    </li>
  )
}

/** Typing a secret, with the home's instructions for where to get it. */
function SecretForm({
  setting,
  problem,
  say,
  onTyped,
  onCancel,
}: {
  setting: DeviceSetting
  problem: SettingsProblem | null
  say: Say
  onTyped: (value: string) => void
  onCancel: () => void
}) {
  const { t } = useTranslation()
  const inputId = useId()
  const problemId = useId()
  const [value, setValue] = useState('')
  const [shown, setShown] = useState(false)
  const maxChars = setting.value.kind === 'secret' ? setting.value.max_chars : 0
  const cleaned = value.trim()
  const canSend = cleaned !== '' && cleaned.length <= maxChars

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault()
    // In a dialog over the thing's sheet: React hands a submit on to the
    // sheet's own form too, which would save it and close it.
    event.stopPropagation()
    if (canSend) onTyped(cleaned)
  }

  return (
    <form onSubmit={submit} className="flex min-h-0 flex-1 flex-col gap-5">
      <h3 className="text-2xl font-semibold text-balance">{say(setting.label)}</h3>
      {setting.help.length > 0 && (
        // On a short screen the steps scroll; what to type stays in sight.
        <ol className="-mx-1 flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-1">
          {setting.help.map((line, index) => (
            <li key={index} className="flex items-start gap-4">
              <span
                aria-hidden
                className="flex size-10 shrink-0 items-center justify-center rounded-full bg-secondary text-lg font-semibold text-secondary-foreground tabular-nums"
              >
                {index + 1}
              </span>
              <span className="pt-1 text-lg text-pretty">{say(line)}</span>
            </li>
          ))}
        </ol>
      )}
      <div className="flex shrink-0 flex-col gap-4 border-t border-border pt-5">
        <div className="relative">
          <Input
            id={inputId}
            aria-label={say(setting.label)}
            // Never kept by the browser: no autofill, no suggestions.
            type={shown ? 'text' : 'password'}
            value={value}
            maxLength={maxChars}
            autoComplete="off"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            aria-invalid={problem !== null || undefined}
            aria-describedby={problem === null ? undefined : problemId}
            className="h-16 pr-18 pl-4 text-xl md:text-xl"
            onChange={(event) => {
              setValue(event.target.value)
            }}
          />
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
        </div>
        {problem !== null && (
          <p id={problemId} role="alert" className="text-base text-pretty text-destructive">
            {t(`things.settings.problem.${problemText(problem)}`)}
          </p>
        )}
        <div className="flex gap-3">
          <Button type="button" variant="secondary" className="h-auto min-h-14 flex-1 text-lg" onClick={onCancel}>
            {t('common.cancel')}
          </Button>
          <Button type="submit" className="h-auto min-h-14 flex-1 text-lg" disabled={!canSend}>
            {t('things.settings.continue')}
          </Button>
        </div>
      </div>
    </form>
  )
}

/** The problems the dialog has its own words for; the PIN's are the pad's. */
type ShownProblem = keyof typeof SHOWN

const SHOWN = {
  not_accepted: true,
  invalid_setting: true,
  not_checked: true,
  try_later: true,
  unknown_setting: true,
  gone: true,
  not_allowed: true,
  failed: true,
} as const

function problemText(problem: SettingsProblem): ShownProblem {
  return Object.hasOwn(SHOWN, problem) ? (problem as ShownProblem) : 'failed'
}

/**
 * A thing's settings, in its sheet: switches and secrets its driver lets
 * the household change from here (a key, say). Every change takes the
 * settings PIN; a home without one chooses it on the way. Nothing typed is
 * kept, by this screen or the browser.
 */
export function ThingSettings({ thing }: { thing: Thing }) {
  const { t } = useTranslation()
  const say = useSay()
  const titleId = useId()
  const [settings, setSettings] = useState<DeviceSettings | null>(null)
  const [step, setStep] = useState<Step | null>(null)
  /** Bumped when the dialog closes: an answer that arrives later opens nothing. */
  const shown = useRef(0)
  /** Whether the home has a settings PIN, once it said. */
  const [pinKnown, setPinKnown] = useState(false)
  const pinSet = usePhonesStore((state) => state.pinSet)
  const pinUnknown = usePhonesStore((state) => state.pinUnknown)
  const noPinYet = pinKnown && !pinSet && !pinUnknown

  useEffect(() => {
    let current = true
    void loadSettings(thing.id).then((result) => {
      if (current && result.ok) setSettings(result.settings)
    })
    void loadPinStatus().then((known) => {
      if (current) setPinKnown(known)
    })
    return () => {
      current = false
    }
  }, [thing.id])

  if (settings === null || settings.settings.length === 0) return null

  const close = () => {
    shown.current += 1
    setStep(null)
  }

  const send = async (current: Extract<Step, { step: 'pin' }>, pin: string) => {
    const mine = shown.current
    const open = () => shown.current === mine
    setStep({ ...current, busy: true })
    if (current.pin.mode === 'choose') {
      const chosen = await chooseFirstPin(pin)
      if (!open()) return
      if (!chosen.ok && chosen.problem === 'failed') {
        setStep({ ...current, pin: { ...current.pin, problem: 'failed' }, busy: false })
        return
      }
      if (!chosen.ok && chosen.problem !== 'pin_wrong') {
        const next = pinStepAfter(current.pin, chosen.problem, chosen.retryAt ?? null)
        setStep(next === null ? { step: 'unknown' } : { ...current, pin: next, busy: false })
        return
      }
      // Chosen (or someone chose one meanwhile): the change itself says which.
    }
    const result = await changeSettings(thing.id, current.changes, pin)
    if (result.ok) {
      // Done even if the dialog was closed meanwhile: the list says so.
      setSettings(result.settings)
      if (open()) setStep(null)
      toast.success(t('things.settings.saved'))
      return
    }
    if (!open()) return
    const next = pinStepAfter(current.pin, result.problem, result.retryAt ?? null)
    if (next !== null) {
      setStep({ ...current, pin: next, busy: false })
      return
    }
    if (result.problem === 'pin_unknown') {
      setStep({ step: 'unknown' })
      return
    }
    // Typed wrong: back to typing it, with what is wrong.
    if (current.typed && (result.problem === 'not_accepted' || result.problem === 'invalid_setting')) {
      setStep({ step: 'secret', setting: current.setting, problem: result.problem })
      return
    }
    setStep({ step: 'problem', setting: current.setting, problem: result.problem, typed: current.typed })
  }

  const removing = step?.step === 'pin' && step.changes.some((change) => change.to.kind === 'clear')
  const pinBody =
    step?.step === 'pin'
      ? t(removing ? 'things.settings.pinRemoveBody' : 'things.settings.pinBody', { name: say(step.setting.label) })
      : ''

  return (
    <section aria-labelledby={titleId} className="flex flex-col gap-3">
      <div className="flex flex-col gap-1">
        <h3 id={titleId} className="text-lg font-semibold">
          {t('things.settings.title')}
        </h3>
        <p className="text-base text-muted-foreground">{t('things.settings.body')}</p>
      </div>
      <ul className="flex flex-col gap-3">
        {settings.settings.map((setting) => (
          <SettingRow key={setting.key} setting={setting} say={say} pin={freshPin(noPinYet)} onChange={setStep} />
        ))}
      </ul>

      <Dialog
        open={step !== null}
        onOpenChange={(open) => {
          if (!open) close()
        }}
      >
        <DialogContent
          showCloseButton={false}
          className={cn(
            'flex max-h-[calc(100dvh-2rem)] flex-col gap-6 p-6 sm:max-w-lg short-wide:max-w-3xl',
            // The key's form scrolls its own steps; the rest scrolls whole.
            step?.step !== 'secret' && 'overflow-y-auto',
          )}
          // The pad takes the focus itself, so typing works at once.
          onOpenAutoFocus={(event) => {
            if (step?.step === 'pin') event.preventDefault()
          }}
        >
          <DialogTitle className="sr-only">{step !== null && 'setting' in step ? say(step.setting.label) : t('things.settings.title')}</DialogTitle>
          <DialogDescription className="sr-only">{pinBody}</DialogDescription>
          {step?.step === 'secret' && (
            <SecretForm
              setting={step.setting}
              problem={step.problem}
              say={say}
              onCancel={close}
              onTyped={(value) => {
                setStep({
                  step: 'pin',
                  setting: step.setting,
                  changes: [{ key: step.setting.key, to: { kind: 'secret', value } }],
                  pin: freshPin(noPinYet),
                  busy: false,
                  typed: true,
                })
              }}
            />
          )}
          {step?.step === 'pin' && (
            <>
              <div className="-m-1 min-h-0 overflow-y-auto p-1">
                <PinPad
                  key={step.pin.mode}
                  mode={step.pin.mode}
                  busy={step.busy}
                  problem={step.pin.problem satisfies PinProblem | null}
                  retryAt={step.pin.retryAt}
                  body={pinBody}
                  onPin={(pin) => {
                    if (!step.busy) void send(step, pin)
                  }}
                />
              </div>
              <Button variant="secondary" className="h-auto min-h-14 w-full shrink-0 text-lg" onClick={close}>
                {t('common.cancel')}
              </Button>
            </>
          )}
          {step?.step === 'unknown' && (
            <div className="flex flex-col items-center gap-4 text-center">
              <span className="flex size-16 items-center justify-center rounded-2xl bg-warning/15 text-warning-strong">
                <Icon name="warning" className="size-8" />
              </span>
              <h3 className="text-2xl font-semibold text-balance">{t('phones.pinUnknown.title')}</h3>
              <Button className="h-auto min-h-14 w-full text-lg" onClick={close}>
                {t('phones.pinUnknown.ok')}
              </Button>
            </div>
          )}
          {step?.step === 'problem' && (
            <div className="flex flex-col gap-5">
              <h3 className="text-2xl font-semibold text-balance">{say(step.setting.label)}</h3>
              <p role="alert" className="text-lg text-pretty">
                {t(`things.settings.problem.${problemText(step.problem)}`)}
              </p>
              <div className="flex gap-3">
                {step.typed && (
                  <Button
                    variant="secondary"
                    className="h-auto min-h-14 flex-1 text-lg"
                    onClick={() => {
                      setStep({ step: 'secret', setting: step.setting, problem: null })
                    }}
                  >
                    {t('things.settings.back')}
                  </Button>
                )}
                <Button className="h-auto min-h-14 flex-1 text-lg" onClick={close}>
                  {t('common.close')}
                </Button>
              </div>
            </div>
          )}
        </DialogContent>
      </Dialog>
    </section>
  )
}
