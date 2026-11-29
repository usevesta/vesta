import { useMemo } from 'react'
import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { Card } from '@/components/ui/card'
import { useNow } from '@/lib/use-now'
import { clockFormats, clockParts } from '@/widgets/clock-weather/clock-format'
import type { WidgetStatusProps } from '@/widgets/types'

export interface ClockWeatherProps extends WidgetStatusProps {
  /** Optional place name shown with the date. */
  label?: string
}

/**
 * Live clock (local time) and date. The time is the tile: it grows with the
 * tile's width (container units), so every size preset reads well from
 * across the room. Narrow tiles stack the date under the time; wide ones
 * set it beside.
 */
export function ClockWeather({ label, pending = false, unavailable = false }: ClockWeatherProps) {
  const { t, i18n } = useTranslation()
  const now = useNow('minute')
  const language = i18n.resolvedLanguage ?? i18n.language
  const formats = useMemo(() => clockFormats(language), [language])
  const { time, period } = clockParts(formats.time, now)

  return (
    <Card
      data-slot="widget"
      data-widget="clock"
      data-pending={pending || undefined}
      data-unavailable={unavailable || undefined}
      aria-busy={pending || undefined}
      className="glass-surface @container h-full justify-center text-base [--card-spacing:--spacing(4)] md:[--card-spacing:--spacing(5)]"
    >
      <div className="flex flex-col gap-3 px-(--card-spacing) @sm:flex-row @sm:items-end @sm:justify-between @sm:gap-6">
        <time
          dateTime={now.toISOString()}
          className="flex items-baseline gap-[0.1em] text-[clamp(3.25rem,24cqi,8rem)] leading-[0.9] font-light tracking-tighter whitespace-nowrap tabular-nums"
        >
          {time}
          {period !== undefined && (
            <span className="text-[0.26em] font-medium tracking-normal text-muted-foreground">{period}</span>
          )}
        </time>
        <div className="flex min-w-0 flex-col gap-0.5 @sm:items-end @sm:pb-[0.4em] @sm:text-right">
          <span className="truncate text-sm font-medium tracking-widest text-muted-foreground uppercase">
            {formats.weekday.format(now)}
          </span>
          <span className="text-xl leading-tight font-medium text-balance @lg:text-2xl">{formats.day.format(now)}</span>
          {/* Said in words at full strength, like every tile (never a dimmed tile). */}
          {unavailable && (
            <span className="mt-1 inline-flex items-center gap-1.5 text-sm leading-tight text-muted-foreground">
              <Icon name="unavailable" className="size-4 shrink-0" />
              {t('widget.unavailable')}
            </span>
          )}
          {label !== undefined && label !== '' && (
            <span className="mt-1 inline-flex min-w-0 items-center gap-1.5 text-sm text-muted-foreground">
              <Icon name="home" className="size-4 shrink-0" />
              <span className="truncate">{label}</span>
            </span>
          )}
        </div>
      </div>
    </Card>
  )
}
