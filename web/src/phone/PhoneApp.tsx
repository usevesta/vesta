import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'

import type { PhoneState } from '@/api/generated/phone-shell'
import { LiveApp } from '@/app/LiveApp'
import { setViewerRole } from '@/app/viewer'
import { Icon } from '@/components/Icon'
import { useNow } from '@/lib/use-now'
import type { PhonePlatform } from '@/platform/phone'
import { HomeMenu } from '@/phone/HomeMenu'
import { homeName, sayNotAnswering, screenOf } from '@/phone/logic'
import { startPhone, usePhoneStore, watchNotAnswering } from '@/phone/phone-store'
import { GoneScreen, JoinedScreen, JoinFailedScreen, JoiningScreen } from '@/phone/ResultScreens'
import { ScanScreen, Viewfinder } from '@/phone/ScanScreen'

/**
 * Says the home is not answering, but only after a while (`QUIET_MS`):
 * until then the phone keeps trying quietly. On a phone this takes the
 * place of the wall panel's connection banner.
 */
function QuietNotice({ name }: { name: string }) {
  const { t } = useTranslation()
  const since = usePhoneStore((s) => s.notAnsweringSince)
  const now = useNow('second')
  useEffect(() => watchNotAnswering(), [])
  if (!sayNotAnswering(since, now.getTime())) return null
  return (
    <div role="status" aria-live="polite" className="animate-in px-4 pb-3 duration-300 fade-in slide-in-from-top-2 md:px-6">
      <div className="glass-surface flex min-h-16 items-center gap-4 rounded-2xl border bg-card px-4 py-3">
        <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-destructive/10 text-destructive">
          <Icon name="connection_lost" className="size-6" />
        </span>
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="text-lg leading-snug font-medium text-balance break-words">
            {t('phone.unreachable.title', { name })}
          </span>
          <span className="text-base text-muted-foreground">{t('phone.unreachable.body')}</span>
        </div>
      </div>
    </div>
  )
}

/**
 * The app on a phone: the same panel UI as the wall's, through the phone's
 * local endpoint, with only what a phone needs around it. With no home yet
 * it is "Scan the code on your wall panel"; then "<home> is ready"; then the
 * home itself, with which home is on screen in its header. When the home
 * lets this phone go (removed, a guest's time over, added again) it says so
 * and offers the ways on.
 */
export function PhoneApp({ phone, initial }: { phone: PhonePlatform; initial: PhoneState }) {
  const { t } = useTranslation()
  const state = usePhoneStore((s) => s.state)
  const adding = usePhoneStore((s) => s.adding)
  const scanning = usePhoneStore((s) => s.scanning)

  useEffect(() => startPhone(phone, initial), [phone, initial])

  const screen = screenOf(state ?? initial, adding)
  const role = screen.kind === 'home' ? screen.home.role : null
  useEffect(() => {
    setViewerRole(role)
    return () => {
      setViewerRole(null)
    }
  }, [role])

  if (scanning) return <Viewfinder />
  switch (screen.kind) {
    case 'starting':
      return null
    case 'scan':
      return <ScanScreen />
    case 'joining':
      return <JoiningScreen />
    case 'joined':
      return <JoinedScreen home={screen.home} name={screen.name} />
    case 'join_failed':
      return <JoinFailedScreen outcome={screen.outcome} />
    case 'gone':
      return <GoneScreen reason={screen.reason} home={screen.home} />
    case 'home': {
      const name = homeName(screen.home, t('phone.yourHome'))
      return (
        <LiveApp
          wallPanel={false}
          homeName={name}
          headerExtra={<HomeMenu home={screen.home} />}
          connection={<QuietNotice name={name} />}
        />
      )
    }
  }
}
