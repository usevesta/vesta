import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'

import { hasKeepRunning, refreshKeepRunning, useKeepRunningStore } from '@/live/kiosk/keep-running'
import { AllowanceRow, OpenOnStartRow } from '@/live/kiosk/KeepRunningRows'
import { platform } from '@/platform'

/**
 * Settings, This screen: what the tablet lets the home do with the screen
 * off. Shows nothing where the home does not run on this device.
 */
export function KeepRunningSettings() {
  const { t } = useTranslation()
  const status = useKeepRunningStore((s) => s.status)
  const failed = useKeepRunningStore((s) => s.failed)

  // What is true now, also if it was changed in the tablet's settings.
  useEffect(() => {
    void refreshKeepRunning(platform())
  }, [])

  if (!hasKeepRunning(status)) return null
  return (
    <div className="flex flex-col gap-4">
      <h3 className="text-sm font-medium text-muted-foreground">{t('keepRunning.title')}</h3>
      <OpenOnStartRow />
      <AllowanceRow ask="battery" />
      <AllowanceRow ask="notice" />
      {failed && (
        <p role="status" className="text-sm text-destructive">
          {t('keepRunning.failed')}
        </p>
      )}
    </div>
  )
}
