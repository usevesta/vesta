/**
 * What "Add a phone" and "Invite someone who isn't here" share: the
 * full-screen frame with "Back" and "Close", one calm message with its
 * buttons, and a big two-line choice.
 */
import { useRef, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import type { IconName } from '@/lib/icons'
import { useStepFocus } from '@/lib/use-step-focus'
import { cn } from '@/lib/utils'

/** One calm message in the middle of the screen, with its buttons below. */
export function Message({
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

export function BigChoice({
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
      // Never sends the form it sits in ("Who is it for?" with a name).
      type="button"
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

/**
 * A screen that takes the whole display, readable from arm's length:
 * "Back" (when `onBack` is given), the title, "Close", and the step in the
 * middle. `focusKey` changes with the step, and the focus moves to its
 * heading (null: the step takes the focus itself).
 */
export function FullScreenFlow({
  open,
  title,
  onClose,
  onBack,
  focusKey,
  children,
}: {
  open: boolean
  title: string
  onClose: () => void
  onBack?: (() => void) | undefined
  focusKey: string | null
  children: ReactNode
}) {
  const { t } = useTranslation()
  const stepArea = useRef<HTMLDivElement>(null)
  useStepFocus(stepArea, focusKey)

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose()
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
            {onBack !== undefined && (
              <Button
                variant="ghost"
                className="h-auto min-h-14 gap-2 rounded-xl px-3 text-lg sm:px-4"
                aria-label={t('phones.flow.back')}
                onClick={onBack}
              >
                <Icon name="move_earlier" className="size-6" />
                <span className="max-sm:hidden">{t('phones.flow.back')}</span>
              </Button>
            )}
          </div>
          {/* Two lines on a phone rather than cut short ("Invite someone who isn't here"). */}
          <DialogTitle className="line-clamp-2 text-center text-xl leading-tight text-balance sm:text-2xl">{title}</DialogTitle>
          <DialogDescription className="sr-only">{t('phones.description')}</DialogDescription>
          <div className="flex justify-end">
            <Button variant="ghost" className="size-14 rounded-xl" aria-label={t('common.close')} onClick={onClose}>
              <Icon name="close" className="size-7" />
            </Button>
          </div>
        </header>
        {/* Tighter on a short, wide screen (a wall tablet in landscape), so each step fits without scrolling. */}
        <div className="flex flex-1 flex-col overflow-y-auto p-4 pb-[max(1rem,env(safe-area-inset-bottom))] sm:p-8 sm:pb-[max(2rem,env(safe-area-inset-bottom))] short-wide:pt-4 short-wide:pb-[max(1rem,env(safe-area-inset-bottom))]">
          <div ref={stepArea} className="my-auto">
            {children}
          </div>
        </div>
      </DialogContent>
    </Dialog>
  )
}
