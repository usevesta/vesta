import { useRef, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import type { IconName } from '@/lib/icons'
import { useStepFocus } from '@/lib/use-step-focus'
import { cn } from '@/lib/utils'

/**
 * One of the phone's own screens, in the first run's plain, wall-first
 * style: what it is about, one sentence, and the way on in big buttons at
 * the bottom (in reach of a thumb).
 */
export function PhoneFrame({
  screen,
  icon,
  tone = 'calm',
  title,
  body,
  onBack,
  children,
  footer,
}: {
  /** Changes when the screen does: the focus moves to its title. */
  screen: string
  icon?: IconName
  tone?: 'calm' | 'good' | 'problem'
  title: string
  body?: ReactNode
  /** A "Back" button in the header. */
  onBack?: () => void
  children?: ReactNode
  footer?: ReactNode
}) {
  const { t } = useTranslation()
  const container = useRef<HTMLDivElement>(null)
  useStepFocus(container, screen)
  return (
    <div
      ref={container}
      className="flex h-dvh w-full flex-col overflow-hidden bg-background pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] text-foreground"
    >
      <header className="flex min-h-20 shrink-0 items-center gap-3 px-4 py-3 md:px-8">
        {onBack === undefined ? (
          <span className="text-2xl font-semibold tracking-tight">{t('app.name')}</span>
        ) : (
          <Button variant="ghost" className="h-auto min-h-14 gap-2 px-4 text-lg" onClick={onBack}>
            <Icon name="move_earlier" className="size-6" />
            {t('phone.back')}
          </Button>
        )}
      </header>
      <main className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 md:px-8">
        <div className="mx-auto flex w-full max-w-2xl animate-in flex-col gap-8 py-6 duration-500 fade-in md:py-10">
          {icon !== undefined && (
            <span
              className={cn(
                'flex size-20 items-center justify-center rounded-3xl',
                tone === 'calm' && 'bg-muted text-muted-foreground',
                tone === 'good' && 'bg-primary/10 text-primary',
                tone === 'problem' && 'bg-destructive/10 text-destructive',
              )}
            >
              <Icon name={icon} className="size-10" />
            </span>
          )}
          <div className="flex flex-col gap-3">
            {/* A home's name may be long, or one long word: it wraps, as names do across the app. */}
            <h1
              data-step-heading
              tabIndex={-1}
              className="text-3xl leading-tight font-semibold tracking-tight text-balance break-words outline-none md:text-4xl"
            >
              {title}
            </h1>
            {body !== undefined && <p className="text-xl text-pretty break-words text-muted-foreground">{body}</p>}
          </div>
          {children}
        </div>
      </main>
      {footer !== undefined && (
        <footer className="shrink-0 border-t border-border px-4 py-4 md:px-8">
          <div className="mx-auto flex w-full max-w-2xl flex-col gap-3">{footer}</div>
        </footer>
      )}
    </div>
  )
}

/**
 * The way-on buttons: a big touch target that grows instead of overflowing
 * when its words carry a long home name ("Remove <home> from this phone").
 */
const WRAPPING = 'h-auto min-h-16 w-full gap-3 px-4 py-3 text-xl whitespace-normal'

/**
 * Up to three lines (on a 320-wide phone, "Remove <a 30-letter home> from
 * this phone" needs them all), then cut with an ellipsis; one long word
 * breaks.
 */
function Label({ children }: { children: ReactNode }) {
  return <span className="line-clamp-3 min-w-0 text-balance wrap-anywhere">{children}</span>
}

export function PrimaryButton({
  busy = false,
  disabled = false,
  icon,
  onClick,
  children,
}: {
  busy?: boolean
  disabled?: boolean
  icon?: IconName
  onClick: () => void
  children: ReactNode
}) {
  return (
    <Button
      className={cn(WRAPPING, 'aria-busy:opacity-100')}
      disabled={busy || disabled}
      aria-busy={busy || undefined}
      onClick={onClick}
    >
      <BusyIcon busy={busy} name={icon} className="size-6" />
      <Label>{children}</Label>
    </Button>
  )
}

export function SecondaryButton({
  disabled = false,
  icon,
  variant = 'secondary',
  onClick,
  children,
}: {
  disabled?: boolean
  icon?: IconName
  variant?: 'secondary' | 'ghost' | 'destructive'
  onClick: () => void
  children: ReactNode
}) {
  return (
    <Button variant={variant} className={WRAPPING} disabled={disabled} onClick={onClick}>
      {icon !== undefined && <Icon name={icon} className="size-6" />}
      <Label>{children}</Label>
    </Button>
  )
}

/** A line that says what went wrong, read out when it appears. */
export function Problem({ text }: { text: string | null }) {
  return (
    <p role="alert" className="min-h-7 text-lg font-medium text-destructive">
      {text}
    </p>
  )
}
