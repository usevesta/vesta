import { useEffect, useMemo, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import type { Dashboard } from '@/api/generated'
import { DashboardScreen } from '@/app/DashboardScreen'
import { ConnectionBanner } from '@/components/shell/ConnectionBanner'
import { EmptyState } from '@/components/shell/EmptyState'
import { useDashboardStore } from '@/live/dashboard-store'
import { startLiveAccounts } from '@/live/accounts'
import { saveLiveDashboard, useHomeItems } from '@/live/editor'
import { DoorbellOverlayView } from '@/live/kiosk/DoorbellOverlayView'
import { startKeepRunning } from '@/live/kiosk/keep-running'
import { KeepRunningOffer } from '@/live/kiosk/KeepRunningOffer'
import { startDoorbell, startScreensaver } from '@/live/kiosk/kiosk'
import { Screensaver } from '@/live/kiosk/Screensaver'
import { startScreenControl } from '@/live/kiosk/screen'
import { liveClient, startLive } from '@/live/live'
import { LiveWidget } from '@/live/LiveWidget'
import { PhoneDoorbell } from '@/live/PhoneDoorbell'
import { phoneDoorbellSettings } from '@/live/phone-doorbell'
import { startLivePhones } from '@/live/phones'
import { captureLiveScene, removeLiveScene, startLiveScenes, useSceneStore } from '@/live/scene-store'
import { startLiveSetup } from '@/live/setup'
import { startLiveThings } from '@/live/things'
import { useConnectionStore } from '@/lib/ws/connection-store'
import { platform } from '@/platform'
import type { SceneEditing } from '@/scenes/scenes'
import { FinishedHint, FirstRun } from '@/setup/FirstRun'
import { useSetupStore } from '@/setup/setup-store'

/**
 * Screensaver and doorbell overlay, configured by the dashboard. The screen
 * stays awake and dims with the screensaver where the device allows it; a
 * wall tablet offers, once, what keeps the home running with the screen off.
 */
function Kiosk({ dashboard }: { dashboard: Dashboard }) {
  const { kiosk, doorbell_overlay: overlay } = dashboard
  useEffect(() => startScreenControl(platform()), [])
  useEffect(() => startKeepRunning(platform()), [])
  useEffect(() => startScreensaver(kiosk, liveClient()), [kiosk])
  useEffect(() => (overlay === undefined ? undefined : startDoorbell(overlay, liveClient())), [overlay])
  return (
    <>
      <Screensaver />
      {overlay !== undefined && <DoorbellOverlayView overlay={overlay} />}
      <KeepRunningOffer />
    </>
  )
}

export interface LiveAppProps {
  onTrySample?: () => void
  /**
   * `false` on a phone (`src/phone/`): no screensaver, the screen is not
   * kept awake, the doorbell shows a notice made for a phone instead of the
   * wall panel's overlay (`src/live/phone-doorbell.ts`), and a home that is
   * not set up yet says so instead of starting its first run (that happens
   * on the wall panel).
   */
  wallPanel?: boolean
  /** On a phone: called as the doorbell's notice shows (the phone vibrates). */
  onDoorbell?: () => void
  /** What to call the home while it is not set up (phones). */
  homeName?: string
  /** Extra header items (a phone's choice of home). */
  headerExtra?: ReactNode
  /** In place of the connection banner (a phone says it more quietly). */
  connection?: ReactNode
}

/**
 * Live mode: one connection to the home (see `src/live/live.ts`); pages
 * and widgets come from the home's dashboard, state from its devices.
 * The screen editor saves back to the home. While the home is not set up,
 * the first run takes the whole screen (`src/setup/`).
 */
export function LiveApp({
  onTrySample,
  wallPanel = true,
  onDoorbell,
  homeName,
  headerExtra,
  connection: phoneConnection,
}: LiveAppProps) {
  const { t } = useTranslation()
  const dashboard = useDashboardStore((s) => s.dashboard)
  const revision = useDashboardStore((s) => s.revision)
  const failed = useDashboardStore((s) => s.failed)
  const status = useConnectionStore((s) => s.status)
  const home = useSetupStore((s) => s.home)
  const { items, ready } = useHomeItems()
  const scenes = useSceneStore((s) => s.scenes)
  const sceneEditing = useMemo<SceneEditing>(
    () => ({ scenes, capture: captureLiveScene, remove: removeLiveScene }),
    [scenes],
  )

  useEffect(() => startLive(), [])
  useEffect(() => startLiveScenes(), [])
  useEffect(() => startLivePhones(), [])
  useEffect(() => startLiveAccounts(), [])
  useEffect(() => startLiveThings(), [])
  useEffect(() => startLiveSetup(), [])

  const connection = phoneConnection ?? (
    <ConnectionBanner
      onRetry={() => {
        liveClient().socket.reconnectNow()
      }}
    />
  )
  if (home?.set_up === false && !wallPanel) {
    const name = homeName ?? home.name ?? t('phone.yourHome')
    return (
      <div className="flex h-dvh w-full flex-col bg-background pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)] text-foreground">
        <header className="flex min-h-20 items-center justify-end px-4 py-3">{headerExtra}</header>
        <EmptyState icon="busy" title={t('phone.settingUp.title', { name })} body={t('phone.settingUp.body')} />
      </div>
    )
  }
  if (home?.set_up === false) {
    return (
      <FirstRun
        dashboard={dashboard}
        revision={revision}
        items={items}
        save={saveLiveDashboard}
        onTrySample={onTrySample}
        banner={connection}
      />
    )
  }

  const phoneDoorbell = home === null ? undefined : phoneDoorbellSettings(dashboard, wallPanel)
  const placeholder = failed ? (
    <EmptyState icon="warning" title={t('dashboard.loadFailedTitle')} body={t('dashboard.loadFailedBody')} />
  ) : (
    <EmptyState
      icon={status === 'open' ? 'loading' : 'connection_lost'}
      title={t('connection.waitingTitle')}
      body={t('connection.waitingBody')}
    />
  )

  return (
    <>
      <DashboardScreen
        // Until the home says whether it is set up, it is not shown (a new home would flash "nothing to show").
        dashboard={home === null ? null : dashboard}
        revision={revision}
        placeholder={placeholder}
        renderWidget={(widget) => <LiveWidget widget={widget} />}
        items={items}
        itemsReady={ready}
        save={saveLiveDashboard}
        scenes={sceneEditing}
        headerExtra={headerExtra}
        banner={
          <>
            {connection}
            {wallPanel && <FinishedHint />}
          </>
        }
      />
      {wallPanel && dashboard !== null && home !== null && <Kiosk dashboard={dashboard} />}
      {phoneDoorbell !== undefined && <PhoneDoorbell overlay={phoneDoorbell} onRing={onDoorbell} />}
    </>
  )
}
