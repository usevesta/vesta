import { useEffect, useId, useRef, useState, type MouseEvent } from 'react'
import { useTranslation } from 'react-i18next'

import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { useNow } from '@/lib/use-now'
import { cn } from '@/lib/utils'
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
 * Size of a key. 64 px; on a short, wide screen (a wall tablet in
 * landscape) 56 px, and 64 px again from 704 px of height up, so the
 * whole pad fits beside its explanation without scrolling.
 */
export const KEY = 'h-16 short-wide:h-14 short-wide:[@media(min-height:44rem)]:h-16'

/**
 * A large numeric pad for the settings PIN. `enter` asks once; `choose`
 * asks twice and only reports a PIN when both were the same. Typing works
 * too: the pad takes the focus when it appears, and digits, Backspace and
 * Enter do what its buttons do. On a tall screen the keys are under the
 * explanation; on a short, wide one (`short-wide`) they are beside it.
 */
export function PinPad({
  mode,
  busy,
  problem,
  retryAt,
  body: enterBody,
  onPin,
}: {
  mode: 'enter' | 'choose'
  busy: boolean
  problem: PinProblem | null
  /** `locked`: when to try again, on this screen's clock. */
  retryAt: string | null
  /** What the PIN is needed for, instead of the usual line (`enter` only). */
  body?: string
  onPin: (pin: string) => void
}) {
  const { t } = useTranslation()
  const titleId = useId()
  const bodyId = useId()
  const pad = useRef<HTMLDivElement>(null)
  const [entry, setEntry] = useState(() => newPinEntry(mode))

  useEffect(() => {
    // A frame later, once the dialog around the pad holds the focus: opened
    // over settings, the settings' own trap would otherwise pull it back.
    const frame = requestAnimationFrame(() => {
      pad.current?.focus({ preventScroll: true })
    })
    return () => {
      cancelAnimationFrame(frame)
    }
  }, [])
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

  /** A tap on a key: the pad keeps the focus (a key that turns disabled would drop it). */
  const tap = (event: MouseEvent<HTMLButtonElement>, action: PinAction) => {
    act(action)
    // `detail` is 0 when the keyboard pressed the button: leave its focus alone.
    if (event.detail > 0) pad.current?.focus({ preventScroll: true })
  }

  const title = entry.mode === 'enter' ? 'enterTitle' : entry.repeating ? 'repeatTitle' : 'chooseTitle'
  const body = entry.mode === 'enter' ? 'enterBody' : entry.repeating ? 'repeatBody' : 'chooseBody'
  const bodyText = entry.mode === 'enter' && enterBody !== undefined ? enterBody : t(`phones.pin.${body}`)
  const count = entry.digits.length
  const entered = count === 1 ? t('phones.pin.enteredOne') : t('phones.pin.entered', { value: count })

  let message: string | null = null
  if (entry.mismatch) message = t('phones.pin.mismatch')
  else if (entry.digits !== '' || entry.repeating) message = null
  else if (problem === 'locked') message = locked ? t('phones.pin.locked', { time: wait }) : t('phones.pin.lockedSoon')
  else if (problem !== null) message = t(`phones.pin.${problem}`)

  return (
    // Focusable, so a physical keyboard reaches the key handler; keys
    // pressed on its buttons bubble up to it too.
    <div
      ref={pad}
      role="group"
      tabIndex={0}
      aria-labelledby={titleId}
      aria-describedby={bodyId}
      className={cn(
        'mx-auto flex w-full max-w-sm flex-col items-center gap-5 rounded-xl outline-none focus-visible:ring-3 focus-visible:ring-ring',
        'short-wide:grid short-wide:max-w-4xl short-wide:grid-cols-[minmax(0,1fr)_minmax(15rem,20rem)] short-wide:gap-x-10 short-wide:gap-y-3',
      )}
      onKeyDown={(event) => {
        if (event.altKey || event.ctrlKey || event.metaKey) return
        if (/^[0-9]$/.test(event.key)) act({ type: 'digit', digit: event.key })
        else if (event.key === 'Backspace') act({ type: 'backspace' })
        // A focused button answers Enter itself.
        else if (event.key === 'Enter' && !(event.target instanceof HTMLButtonElement)) act({ type: 'submit' })
        else return
        event.preventDefault()
      }}
    >
      <div className="flex flex-col items-center gap-2 text-center short-wide:col-start-1 short-wide:row-start-1 short-wide:items-start short-wide:self-end short-wide:text-left">
        <h3 id={titleId} className="text-2xl font-semibold">
          {t(`phones.pin.${title}`)}
        </h3>
        <p id={bodyId} className="text-base text-muted-foreground">
          {bodyText}
        </p>
      </div>

      <div
        role="status"
        className="flex h-8 items-center justify-center gap-3 short-wide:col-start-1 short-wide:row-start-2 short-wide:justify-start"
      >
        {/* What a screen reader announces as digits come and go. */}
        <span className="sr-only">{entered}</span>
        {Array.from({ length: Math.max(entry.digits.length, 4) }, (_, index) => (
          <span
            key={index}
            aria-hidden
            className={
              index < entry.digits.length
                ? 'size-4 rounded-full bg-foreground'
                : 'size-4 rounded-full border-2 border-muted-foreground/50'
            }
          />
        ))}
      </div>

      <p
        role="alert"
        className="min-h-6 text-center text-base font-medium text-destructive short-wide:col-start-1 short-wide:row-start-3 short-wide:self-start short-wide:text-left"
      >
        {message}
      </p>

      <div className="grid w-full grid-cols-3 gap-3 short-wide:col-start-2 short-wide:row-span-3 short-wide:row-start-1 short-wide:gap-2">
        {DIGITS.map((digit) => (
          <Button
            key={digit}
            variant="secondary"
            className={cn(KEY, 'text-3xl font-medium')}
            disabled={disabled || entry.digits.length >= PIN_MAX_DIGITS}
            onClick={(event) => {
              tap(event, { type: 'digit', digit })
            }}
          >
            {digit}
          </Button>
        ))}
        <Button
          variant="ghost"
          className={KEY}
          aria-label={t('phones.pin.delete')}
          disabled={disabled || entry.digits === ''}
          onClick={(event) => {
            tap(event, { type: 'backspace' })
          }}
        >
          <Icon name="backspace" className="size-8" />
        </Button>
        <Button
          variant="secondary"
          className={cn(KEY, 'text-3xl font-medium')}
          disabled={disabled || entry.digits.length >= PIN_MAX_DIGITS}
          onClick={(event) => {
            tap(event, { type: 'digit', digit: '0' })
          }}
        >
          0
        </Button>
        <Button
          className={cn(KEY, 'gap-2 text-xl aria-busy:opacity-100')}
          disabled={disabled || !pinComplete(entry)}
          aria-busy={busy || undefined}
          onClick={(event) => {
            tap(event, { type: 'submit' })
          }}
        >
          <BusyIcon busy={busy} className="size-6" />
          {t('phones.pin.ok')}
        </Button>
      </div>
    </div>
  )
}
