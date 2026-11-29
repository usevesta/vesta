import { useId } from 'react'
import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'
import { allow, allowanceOf, setOpenOnStart, useKeepRunningStore, type Ask } from '@/live/kiosk/keep-running'
import { platform } from '@/platform'

/**
 * One thing the tablet may allow (the notice, or running with the screen
 * off): why, then the tablet's own question, or its settings after a "no".
 * `later` adds where to change it afterwards (in the one-time offer).
 */
export function AllowanceRow({ ask, later = false }: { ask: Ask; later?: boolean }) {
  const { t } = useTranslation()
  const allowance = useKeepRunningStore((s) => allowanceOf(s.status, ask))
  const busy = useKeepRunningStore((s) => s.busy)
  if (allowance === 'not_needed') return null

  const refused = allowance === 'refused'
  return (
    <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:gap-4">
      <span className="flex flex-1 flex-col gap-0.5">
        <span className="text-base font-medium">{t(`keepRunning.${ask}.label`)}</span>
        <span className="text-sm text-muted-foreground">
          {refused ? t(`keepRunning.${ask}.refused`) : t(`keepRunning.${ask}.why`)}
          {refused && later && ` ${t('keepRunning.offer.later')}`}
        </span>
      </span>
      {allowance === 'allowed' ? (
        <span className="flex min-h-14 shrink-0 items-center gap-2 text-base text-muted-foreground">
          <Icon name="success" className="size-5" />
          {t('keepRunning.allowed')}
        </span>
      ) : (
        <Button
          variant={refused ? 'secondary' : 'default'}
          className="h-auto min-h-14 shrink-0 text-base"
          disabled={busy}
          onClick={() => {
            void allow(platform(), ask)
          }}
        >
          {refused ? t('keepRunning.openSettings') : t('keepRunning.allow')}
        </Button>
      )}
    </div>
  )
}

/** "Open VESTA when this tablet starts": only where the tablet can do it. */
export function OpenOnStartRow() {
  const { t } = useTranslation()
  const id = useId()
  const on = useKeepRunningStore((s) => s.status.open_on_start)
  const busy = useKeepRunningStore((s) => s.busy)
  if (on === null) return null

  return (
    <label htmlFor={id} className="flex min-h-14 cursor-pointer items-center gap-4">
      <span className="flex flex-1 flex-col gap-0.5">
        <span className="text-base font-medium">{t('keepRunning.openOnStart.label')}</span>
        <span className="text-sm text-muted-foreground">{t('keepRunning.openOnStart.hint')}</span>
      </span>
      <Switch
        id={id}
        size="lg"
        checked={on}
        busy={busy}
        onCheckedChange={(next) => {
          void setOpenOnStart(platform(), next)
        }}
      />
    </label>
  )
}
