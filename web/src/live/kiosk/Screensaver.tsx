import { useEffect, useLayoutEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { useDeviceStore } from '@/live/device-store'
import { driftOffset, homeGlance, isNight, NIGHT_DIM, type GlanceItem } from '@/live/kiosk/ambient'
import { selectScreensaverVisible, useKioskStore, wakeScreen } from '@/live/kiosk/kiosk'
import type { IconName } from '@/lib/icons'
import { useNow } from '@/lib/use-now'
import { cn } from '@/lib/utils'
import { clockFormats, clockParts } from '@/widgets/clock-weather/clock-format'

/** How long the screensaver takes to cover the screen (`duration-1000` below). */
const FADE_IN_MS = 1_000
/** How long the screensaver takes to fade away once woken. */
const FADE_OUT_MS = 300

/** Names listed in full before the rest become "2 more". */
const MAX_NAMES = 3

const GLANCE_ICONS: Record<GlanceItem['kind'], IconName> = {
  open: 'door_open',
  charging: 'charging',
  lights_on: 'light',
}

/** True while `shown`, and for `ms` after it ends, so a fade-out can play. */
function useLingering(shown: boolean, ms: number): boolean {
  const [wasShown, setWasShown] = useState(shown)
  const [lingering, setLingering] = useState(false)
  if (shown !== wasShown) {
    setWasShown(shown)
    setLingering(!shown)
  }
  useEffect(() => {
    if (!lingering) return undefined
    const timer = setTimeout(() => {
      setLingering(false)
    }, ms)
    return () => {
      clearTimeout(timer)
    }
  }, [lingering, ms])
  return shown || lingering
}

/** What matters in the home right now, in plain words. Nothing when all is quiet. */
function HomeGlance({ language }: { language: string }) {
  const { t } = useTranslation()
  const synced = useDeviceStore((s) => s.synced)
  const devices = useDeviceStore((s) => s.devices)
  const endpoints = useDeviceStore((s) => s.endpoints)
  const items = useMemo(() => homeGlance({ synced, devices, endpoints }), [synced, devices, endpoints])
  const list = useMemo(() => new Intl.ListFormat(language, { style: 'long', type: 'conjunction' }), [language])

  const describe = (item: GlanceItem): string => {
    switch (item.kind) {
      case 'open': {
        const shown = item.names.length > MAX_NAMES ? item.names.slice(0, MAX_NAMES - 1) : item.names
        const more = item.names.length - shown.length
        const names = more > 0 ? [...shown, t('screensaver.more', { count: more })] : shown
        return t('screensaver.open', { names: list.format(names) })
      }
      case 'charging':
        return t('screensaver.charging')
      case 'lights_on':
        return item.count === 1 ? t('screensaver.lightOn') : t('screensaver.lightsOn', { count: item.count })
    }
  }

  if (items.length === 0) return null
  return (
    <span className="mt-[2vmin] flex max-w-[88vw] flex-wrap items-center justify-center gap-x-[5vmin] gap-y-2 text-[clamp(1.125rem,3vmin,1.75rem)] leading-snug">
      {items.map((item) => (
        <span key={item.kind} className="inline-flex min-w-0 items-center gap-[0.5em]">
          <Icon name={GLANCE_ICONS[item.kind]} className="size-[1.1em] shrink-0" />
          <span className="min-w-0 text-balance">{describe(item)}</span>
        </span>
      ))}
    </span>
  )
}

/**
 * Once the screensaver covers the whole screen, mark the document
 * (`data-asleep`): the screen underneath stops drawing and animating
 * ("asleep" in index.css). The mark goes before the screensaver starts to
 * fade away (a layout effect runs before the browser paints), so the
 * screen is already back under it and waking stays instant.
 */
function useAsleepMark(covering: boolean): void {
  useLayoutEffect(() => {
    if (!covering) return undefined
    const root = document.documentElement
    const timer = setTimeout(() => {
      root.dataset.asleep = ''
    }, FADE_IN_MS)
    return () => {
      clearTimeout(timer)
      delete root.dataset.asleep
    }
  }, [covering])
}

/**
 * Clock, date and the home at a glance. The whole block wanders a few
 * pixels every minute (transform only), so nothing burns into the screen.
 * At night all of it dims together, once: words dimmed twice would be too
 * faint to read (`NIGHT_DIM`).
 */
function ScreensaverFace() {
  const { t, i18n } = useTranslation()
  const now = useNow('minute')
  const language = i18n.resolvedLanguage ?? i18n.language
  const formats = useMemo(() => clockFormats(language), [language])
  const { time, period } = clockParts(formats.time, now)
  const drift = driftOffset(Math.floor(now.getTime() / 60_000))

  return (
    <span
      className="absolute inset-0 flex flex-col items-center justify-center gap-[1.5vmin] px-6 transition-[transform,opacity] duration-[20s] ease-in-out will-change-transform motion-reduce:transition-none"
      style={{
        transform: `translate3d(${String(drift.x)}px, ${String(drift.y)}px, 0)`,
        opacity: isNight(now) ? NIGHT_DIM : 1,
      }}
    >
      <span className="text-[clamp(1.25rem,3.6vmin,2.25rem)] font-medium tracking-wide first-letter:uppercase">
        {formats.weekday.format(now)}, {formats.day.format(now)}
      </span>
      <time
        dateTime={now.toISOString()}
        className="flex items-baseline gap-[0.08em] text-[clamp(4.5rem,26vmin,18rem)] leading-[0.95] font-extralight tracking-tighter tabular-nums"
      >
        {time}
        {period !== undefined && <span className="text-[0.2em] font-normal tracking-normal">{period}</span>}
      </time>
      <HomeGlance language={language} />
      <span className="absolute inset-x-6 bottom-[max(7vh,env(safe-area-inset-bottom))] text-center text-base">
        {t('screensaver.hint')}
      </span>
    </span>
  )
}

/**
 * Dim full-screen overlay while nobody uses the panel. Where the device can
 * dim its backlight it does so as well (`startScreenControl`); the overlay
 * stays either way, so the tap that wakes it is swallowed here and never
 * switches anything underneath. It fades in slowly and away quickly.
 */
export function Screensaver() {
  const { t } = useTranslation()
  const visible = useKioskStore(selectScreensaverVisible)
  const mounted = useLingering(visible, FADE_OUT_MS)
  useAsleepMark(visible)
  if (!mounted) return null
  return (
    <button
      type="button"
      data-slot="screensaver"
      aria-label={t('screensaver.hint')}
      tabIndex={visible ? 0 : -1}
      className={cn(
        'fixed inset-0 z-60 cursor-default overflow-hidden bg-scrim text-scrim-foreground outline-none select-none fill-mode-both',
        // `pointer-events-auto`: an open dialog makes the page ignore taps
        // outside itself (`body { pointer-events: none }`), and the wake tap
        // must land here, never on a button of a dialog left open underneath
        // (it could be "Open the door").
        visible
          ? 'pointer-events-auto animate-in duration-1000 fade-in'
          : 'pointer-events-none animate-out duration-300 fade-out',
      )}
      onClick={wakeScreen}
    >
      <ScreensaverFace />
    </button>
  )
}
