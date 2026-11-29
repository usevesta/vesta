import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { useNow } from '@/lib/use-now'
import { newPinEntry, PIN_MAX_DIGITS, pinComplete, pinStep, secondsUntil, type PinAction } from '@/phones/logic'
import type { PinProblem } from '@/phones/phones-store'

const DIGITS = ['1', '2', '3', '4', '5', '6', '7', '8', '9'] as const

/** "45 s" under a minute, "3 min" above; null once the wait is over. */
function useWait(retryAt: string | null): string | null {
  const { t } = useTranslation()
  const now = useNow('second')
  if (retryAt === null) return null
  const seconds = secondsUntil(retryAt, now)
  if (seconds <= 0) return null
  return seconds < 90 ? t('phones.pin.seconds', { value: seconds }) : t('phones.pin.minutes', { value: Math.ceil(seconds / 60) })
}

/**
 * A large numeric pad for the settings PIN. `enter` asks once; `choose`
 * asks twice and only reports a PIN when both were the same.
 */
export function PinPad({
  mode,
  busy,
  problem,
  retryAt,
  onPin,
}: {
  mode: 'enter' | 'choose'
  busy: boolean
  problem: PinProblem | null
  retryAt: string | null
  onPin: (pin: string) => void
}) {
  const { t } = useTranslation()
  const [entry, setEntry] = useState(() => newPinEntry(mode))
  const wait = useWait(problem === 'locked' ? retryAt : null)
  // Locked with no time given: let them try; the home says no if it is too soon.
  const locked = wait !== null
  const disabled = busy || locked

  const act = (action: PinAction) => {
    if (disabled) return
    const step = pinStep(entry, action)
    setEntry(step.entry)
    if (step.pin !== null) onPin(step.pin)
  }

  const title = entry.mode === 'enter' ? 'enterTitle' : entry.repeating ? 'repeatTitle' : 'chooseTitle'
  const body = entry.mode === 'enter' ? 'enterBody' : entry.repeating ? 'repeatBody' : 'chooseBody'

  let message: string | null = null
  if (entry.mismatch) message = t('phones.pin.mismatch')
  else if (entry.digits !== '' || entry.repeating) message = null
  else if (problem === 'locked') message = locked ? t('phones.pin.locked', { time: wait }) : t('phones.pin.lockedSoon')
  else if (problem !== null) message = t(`phones.pin.${problem}`)

  return (
    <div
      className="mx-auto flex w-full max-w-sm flex-col items-center gap-5"
      onKeyDown={(event) => {
        if (/^[0-9]$/.test(event.key)) act({ type: 'digit', digit: event.key })
        else if (event.key === 'Backspace') act({ type: 'backspace' })
        else if (event.key === 'Enter' && !(event.target instanceof HTMLButtonElement)) act({ type: 'submit' })
      }}
    >
      <div className="flex flex-col items-center gap-2 text-center">
        <h3 className="text-2xl font-semibold">{t(`phones.pin.${title}`)}</h3>
        <p className="text-base text-muted-foreground">{t(`phones.pin.${body}`)}</p>
      </div>

      <div
        role="status"
        aria-label={t('phones.pin.entered', { value: entry.digits.length })}
        className="flex h-8 items-center justify-center gap-3"
      >
        {Array.from({ length: Math.max(entry.digits.length, 4) }, (_, index) => (
          <span
            key={index}
            className={
              index < entry.digits.length
                ? 'size-4 rounded-full bg-foreground'
                : 'size-4 rounded-full border-2 border-muted-foreground/50'
            }
          />
        ))}
      </div>

      <p role="alert" className="min-h-6 text-center text-base font-medium text-destructive">
        {message}
      </p>

      <div className="grid w-full grid-cols-3 gap-3">
        {DIGITS.map((digit) => (
          <Button
            key={digit}
            variant="secondary"
            className="h-auto min-h-16 text-3xl font-medium"
            disabled={disabled || entry.digits.length >= PIN_MAX_DIGITS}
            onClick={() => {
              act({ type: 'digit', digit })
            }}
          >
            {digit}
          </Button>
        ))}
        <Button
          variant="ghost"
          className="h-auto min-h-16"
          aria-label={t('phones.pin.delete')}
          disabled={disabled || entry.digits === ''}
          onClick={() => {
            act({ type: 'backspace' })
          }}
        >
          <Icon name="backspace" className="size-8" />
        </Button>
        <Button
          variant="secondary"
          className="h-auto min-h-16 text-3xl font-medium"
          disabled={disabled || entry.digits.length >= PIN_MAX_DIGITS}
          onClick={() => {
            act({ type: 'digit', digit: '0' })
          }}
        >
          0
        </Button>
        <Button
          className="h-auto min-h-16 gap-2 text-xl aria-busy:opacity-100"
          disabled={disabled || !pinComplete(entry)}
          aria-busy={busy || undefined}
          onClick={() => {
            act({ type: 'submit' })
          }}
        >
          <BusyIcon busy={busy} className="size-6" />
          {t('phones.pin.ok')}
        </Button>
      </div>
    </div>
  )
}
