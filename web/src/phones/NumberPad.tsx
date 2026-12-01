import { useEffect, useId, useRef, useState, type MouseEvent } from 'react'
import { useTranslation } from 'react-i18next'

import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { KEY } from '@/phones/PinPad'

/** The number an invited phone shows: six digits, read out as "481 273". */
export const NUMBER_DIGITS = 6

const DIGITS = ['1', '2', '3', '4', '5', '6', '7', '8', '9'] as const

/**
 * A large pad for the number on the invited person's phone. Unlike the
 * PIN, the digits are shown: the person reads them out over a call and
 * the admin checks what was typed. Typing works too (digits, Backspace,
 * Enter). On a short, wide screen the keys are beside the explanation.
 */
export function NumberPad({
  title,
  busy,
  problem,
  onNumber,
}: {
  title: string
  busy: boolean
  /** What went wrong with the last number, already in words; null for nothing. */
  problem: string | null
  onNumber: (number: string) => void
}) {
  const { t } = useTranslation()
  const titleId = useId()
  const pad = useRef<HTMLDivElement>(null)
  const [digits, setDigits] = useState('')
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

  const add = (digit: string) => {
    if (busy || digits.length >= NUMBER_DIGITS) return
    setDigits(digits + digit)
  }
  const back = () => {
    if (!busy) setDigits(digits.slice(0, -1))
  }
  const submit = () => {
    if (busy || digits.length !== NUMBER_DIGITS) return
    setDigits('')
    onNumber(digits)
  }
  /** A tap on a key: the pad keeps the focus (a key that turns disabled would drop it). */
  const tap = (event: MouseEvent<HTMLButtonElement>, act: () => void) => {
    act()
    if (event.detail > 0) pad.current?.focus({ preventScroll: true })
  }

  return (
    <div
      ref={pad}
      role="group"
      tabIndex={0}
      aria-labelledby={titleId}
      className={cn(
        'mx-auto flex w-full max-w-sm flex-col items-center gap-5 rounded-xl outline-none focus-visible:ring-3 focus-visible:ring-ring',
        'short-wide:grid short-wide:max-w-4xl short-wide:grid-cols-[minmax(0,1fr)_minmax(15rem,20rem)] short-wide:gap-x-10 short-wide:gap-y-3',
      )}
      onKeyDown={(event) => {
        if (event.altKey || event.ctrlKey || event.metaKey) return
        if (/^[0-9]$/.test(event.key)) add(event.key)
        else if (event.key === 'Backspace') back()
        else if (event.key === 'Enter' && !(event.target instanceof HTMLButtonElement)) submit()
        else return
        event.preventDefault()
      }}
    >
      <h3
        id={titleId}
        className="text-center text-2xl font-semibold text-balance short-wide:col-start-1 short-wide:row-start-1 short-wide:self-end short-wide:text-left"
      >
        {title}
      </h3>

      <output
        aria-live="polite"
        className="flex items-center justify-center gap-2 short-wide:col-start-1 short-wide:row-start-2 short-wide:justify-start"
      >
        {Array.from({ length: NUMBER_DIGITS }, (_, index) => (
          <span
            key={index}
            className={cn(
              'flex h-14 w-10 items-center justify-center rounded-lg border-2 text-3xl font-semibold tabular-nums',
              index < digits.length ? 'border-foreground' : 'border-muted-foreground/40',
              // Read out in two halves: "481 273".
              index === 3 && 'ml-3',
            )}
          >
            {digits[index] ?? ''}
          </span>
        ))}
      </output>

      <p
        role="alert"
        className="min-h-6 text-center text-base font-medium text-pretty text-destructive short-wide:col-start-1 short-wide:row-start-3 short-wide:self-start short-wide:text-left"
      >
        {digits === '' ? problem : null}
      </p>

      <div className="grid w-full grid-cols-3 gap-3 short-wide:col-start-2 short-wide:row-span-3 short-wide:row-start-1 short-wide:gap-2">
        {DIGITS.map((digit) => (
          <Button
            key={digit}
            variant="secondary"
            className={cn(KEY, 'text-3xl font-medium')}
            disabled={busy || digits.length >= NUMBER_DIGITS}
            onClick={(event) => {
              tap(event, () => {
                add(digit)
              })
            }}
          >
            {digit}
          </Button>
        ))}
        <Button
          variant="ghost"
          className={KEY}
          aria-label={t('phones.pin.delete')}
          disabled={busy || digits === ''}
          onClick={(event) => {
            tap(event, back)
          }}
        >
          <Icon name="backspace" className="size-8" />
        </Button>
        <Button
          variant="secondary"
          className={cn(KEY, 'text-3xl font-medium')}
          disabled={busy || digits.length >= NUMBER_DIGITS}
          onClick={(event) => {
            tap(event, () => {
              add('0')
            })
          }}
        >
          0
        </Button>
        <Button
          className={cn(KEY, 'gap-2 text-xl aria-busy:opacity-100')}
          disabled={busy || digits.length !== NUMBER_DIGITS}
          aria-busy={busy || undefined}
          onClick={(event) => {
            tap(event, submit)
          }}
        >
          <BusyIcon busy={busy} className="size-6" />
          {t('phones.pin.ok')}
        </Button>
      </div>
    </div>
  )
}
