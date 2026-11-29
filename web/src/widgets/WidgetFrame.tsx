import { useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { Card } from '@/components/ui/card'
import type { IconName } from '@/lib/icons'
import { cn } from '@/lib/utils'
import type { WidgetStatusProps } from '@/widgets/types'

/**
 * The kind of thing a tile controls. It picks the tile's accent (see
 * "Tiles" in index.css): warm for lights, cool for fans… Without one the
 * tile uses the app's own accent.
 */
export type WidgetTone = 'light' | 'climate' | 'power' | 'cover' | 'clean'

export interface WidgetFrameProps extends WidgetStatusProps {
  icon: IconName
  title: string
  /** Short state line under the title, e.g. "On · 80%". */
  subtitle?: ReactNode
  /** On, running, open: the tile looks lit (tinted surface, bright icon). */
  active?: boolean
  tone?: WidgetTone
  /** Extra classes for the icon itself, e.g. a turning fan (see `.tile-spin`). */
  iconClassName?: string
  /** Control at the end of the header row, e.g. an on/off switch. */
  headerAction?: ReactNode
  /**
   * id of the header control. The whole header row then acts as its label,
   * so the touch target is the full width of the tile.
   */
  headerControlId?: string
  className?: string
  children?: ReactNode
}

/**
 * True from the moment `lit` turns true while the tile is shown, until it
 * turns false: what was already on when the tile appeared (another page,
 * the app starting) is not "just turned on".
 */
function useTurnedOn(lit: boolean): boolean {
  const [wasLit, setWasLit] = useState(lit)
  const [turnedOn, setTurnedOn] = useState(false)
  if (lit !== wasLit) {
    setWasLit(lit)
    setTurnedOn(lit)
  }
  return turnedOn
}

/**
 * Common tile chrome: icon, name, state line, and the states you can read
 * from across the room. Active tiles are tinted with their accent, idle
 * ones recede, one that is not responding dims its icon and controls and
 * says so (its name and that line stay at full strength). While a command
 * waits for the device the tile gets a ring and `aria-busy`; the control
 * that sent it shows its own spinner. State is never color alone: the
 * state line says it in words.
 */
export function WidgetFrame({
  icon,
  title,
  subtitle,
  active = false,
  tone,
  iconClassName,
  headerAction,
  headerControlId,
  pending = false,
  unavailable = false,
  className,
  children,
}: WidgetFrameProps) {
  const { t } = useTranslation()

  const status = unavailable ? (
    <span className="inline-flex items-center gap-1.5">
      <Icon name="unavailable" className="size-4" />
      {t('widget.unavailable')}
    </span>
  ) : (
    subtitle
  )

  const lit = active && !unavailable
  const turnedOn = useTurnedOn(lit)
  const dimmed = unavailable && 'opacity-60'

  const header = (
    <>
      <span
        data-slot="widget-icon"
        className={cn('flex size-12 shrink-0 items-center justify-center rounded-2xl', dimmed)}
      >
        <Icon name={icon} className={cn('size-6', lit && iconClassName)} />
      </span>
      <span
        className={cn(
          'flex min-w-0 flex-1 flex-col gap-0.5',
          // A narrow tile has no room for the name between the icon and the
          // switch: the name takes its own line under them instead of vanishing.
          headerAction != null && 'order-last basis-full @[16rem]:order-none @[16rem]:basis-0',
        )}
      >
        <span className="line-clamp-2 text-lg leading-tight font-semibold tracking-tight break-words">{title}</span>
        {status != null && (
          <span
            className={cn(
              'text-sm tabular-nums transition-colors',
              // "Not responding" must never be cut short.
              unavailable ? 'leading-tight break-words' : 'truncate',
              lit ? 'font-medium text-foreground/85' : 'text-muted-foreground',
            )}
          >
            {status}
          </span>
        )}
      </span>
      {headerAction != null && <span className={cn('flex shrink-0', dimmed)}>{headerAction}</span>}
    </>
  )

  const headerClass = 'flex min-h-14 flex-wrap items-center justify-between gap-3 px-(--card-spacing) @[16rem]:flex-nowrap'

  return (
    <Card
      data-slot="widget"
      data-tone={tone}
      data-active={lit || undefined}
      data-turned-on={turnedOn || undefined}
      data-pending={pending || undefined}
      data-unavailable={unavailable || undefined}
      aria-busy={pending || undefined}
      className={cn(
        'glass-surface @container h-full gap-4 rounded-2xl text-base shadow-xs [--card-spacing:--spacing(4)] md:[--card-spacing:--spacing(5)] dark:shadow-none',
        pending && 'ring-2',
        className,
      )}
    >
      {headerControlId === undefined ? (
        <div className={headerClass}>{header}</div>
      ) : (
        <label
          htmlFor={headerControlId}
          className={cn(headerClass, unavailable ? 'cursor-default' : 'cursor-pointer')}
        >
          {header}
        </label>
      )}
      {children != null && (
        <div className={cn('flex flex-1 flex-col justify-end gap-4 px-(--card-spacing)', dimmed)}>{children}</div>
      )}
    </Card>
  )
}
