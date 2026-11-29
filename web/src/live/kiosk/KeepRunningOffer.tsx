import { useTranslation } from 'react-i18next'

import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { allowanceOf, closeOffer, useKeepRunningStore } from '@/live/kiosk/keep-running'
import { AllowanceRow } from '@/live/kiosk/KeepRunningRows'

/**
 * Once per screen, on a tablet that has never been asked: the notice and
 * running with the screen off, each with why, through the tablet's own
 * questions. Closing it (answered or not) is final; Settings, This screen
 * has the same rows afterwards.
 */
export function KeepRunningOffer() {
  const { t } = useTranslation()
  const offer = useKeepRunningStore((s) => s.offer)
  const status = useKeepRunningStore((s) => s.status)
  const answered = offer.every((ask) => allowanceOf(status, ask) !== 'ask')

  return (
    <Dialog
      open={offer.length > 0}
      onOpenChange={(open) => {
        if (!open) closeOffer()
      }}
    >
      <DialogContent className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle className="text-2xl">{t('keepRunning.offer.title')}</DialogTitle>
          <DialogDescription className="text-base">{t('keepRunning.offer.body')}</DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-6 py-2">
          {offer.map((ask) => (
            <AllowanceRow key={ask} ask={ask} later />
          ))}
        </div>
        <DialogFooter>
          <Button
            variant={answered ? 'default' : 'secondary'}
            className="h-auto min-h-14 text-base"
            onClick={closeOffer}
          >
            {answered ? t('keepRunning.offer.done') : t('keepRunning.offer.notNow')}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
