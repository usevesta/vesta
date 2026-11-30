/**
 * On the phone's home screen, while its check before a door is not tied to
 * the faces and fingerprints set up on it (docs/architecture/away-from-home.md,
 * section 3):
 * - right after joining, and on a phone that joined before this version:
 *   "One more step: confirm it's you", at home; no PIN;
 * - after a face or fingerprint changed: doors stay shut from this phone
 *   until someone types the settings PIN here, at home.
 *
 * Members and admins only: a guest's phone opens no doors.
 */
import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'

import type { PhoneHome } from '@/api/generated/phone-shell'
import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { usePhoneStore } from '@/phone/phone-store'
import {
  closeTiePin,
  confirmItsMe,
  loadTie,
  resetTie,
  submitTiePin,
  tieLater,
  useTieStore,
  type PromptWords,
} from '@/phone/tie-store'
import { PinPad } from '@/phones/PinPad'

export function TieNotice({ home }: { home: PhoneHome }) {
  const { t } = useTranslation()
  const platform = usePhoneStore((s) => s.platform)
  const state = useTieStore((s) => s.state)
  const later = useTieStore((s) => s.later)
  const busy = useTieStore((s) => s.busy)
  const pin = useTieStore((s) => s.pin)
  const said = useTieStore((s) => s.said)
  const guest = home.role === 'guest'

  useEffect(() => {
    if (platform === null || guest) return undefined
    void loadTie(platform, home.id)
    // Back from the phone's settings (a face added, or set up): look again.
    const again = () => {
      if (document.visibilityState === 'visible') void loadTie(platform, home.id)
    }
    document.addEventListener('visibilitychange', again)
    return () => {
      document.removeEventListener('visibilitychange', again)
      resetTie()
    }
  }, [platform, home.id, guest])

  if (platform === null || guest) return null
  const words: PromptWords = { prompt: t('phone.tie.prompt'), cancel: t('phoneConfirm.cancel') }
  const changed = state === 'changed'
  const asking = state === 'not_tied' || changed
  const show = (asking && !later) || said !== null
  if (!show && pin === null) return null

  return (
    <>
      {show && (
        <div role="status" aria-live="polite" className="px-4 pb-3 md:px-6">
          <div className="glass-surface flex flex-col gap-3 rounded-2xl border bg-card px-4 py-3">
            <div className="flex items-start gap-4">
              <span
                className={
                  changed
                    ? 'flex size-12 shrink-0 items-center justify-center rounded-xl bg-warning/15 text-warning-strong'
                    : 'flex size-12 shrink-0 items-center justify-center rounded-xl bg-primary/10 text-primary'
                }
              >
                <Icon name="confirm_its_you" className="size-6" />
              </span>
              <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                {asking && (
                  <>
                    <span className="text-lg leading-snug font-medium text-balance">
                      {changed ? t('phone.tie.changedTitle') : t('phone.tie.notTiedTitle')}
                    </span>
                    <span className="text-base text-pretty text-muted-foreground">
                      {changed ? t('phone.tie.changedBody') : t('phone.tie.notTiedBody')}
                    </span>
                  </>
                )}
                {said !== null && (
                  <span className={asking ? 'text-base text-pretty' : 'text-lg leading-snug text-pretty'}>
                    {t(`phone.tie.said.${said}`)}
                  </span>
                )}
              </div>
            </div>
            {asking && (
              <div className="flex flex-wrap gap-2">
                <Button
                  className="h-auto min-h-14 flex-1 gap-2 text-lg"
                  disabled={busy}
                  onClick={() => void confirmItsMe(platform, words)}
                >
                  <BusyIcon busy={busy && pin === null} className="size-5" />
                  {t('phone.tie.confirm')}
                </Button>
                {!changed && (
                  <Button variant="secondary" className="h-auto min-h-14 flex-1 text-lg" disabled={busy} onClick={tieLater}>
                    {t('phone.tie.later')}
                  </Button>
                )}
              </div>
            )}
          </div>
        </div>
      )}
      <Dialog
        open={pin !== null}
        onOpenChange={(open) => {
          if (!open && !busy) closeTiePin()
        }}
      >
        <DialogContent
          showCloseButton={false}
          className="flex max-h-[calc(100dvh-2rem)] flex-col gap-6 p-6 sm:max-w-md"
          onOpenAutoFocus={(event) => {
            event.preventDefault()
          }}
        >
          <DialogTitle className="sr-only">{t('phone.tie.pinTitle')}</DialogTitle>
          <DialogDescription className="sr-only">{t('phone.tie.pinBody')}</DialogDescription>
          {pin !== null && (
            <>
              <div className="-m-1 min-h-0 overflow-y-auto p-1">
                <PinPad
                  mode="enter"
                  busy={busy}
                  problem={pin.problem}
                  retryAt={pin.retryAt}
                  body={t('phone.tie.pinBody')}
                  onPin={(typed) => {
                    void submitTiePin(platform, typed, words)
                  }}
                />
              </div>
              <Button
                variant="secondary"
                className="h-auto min-h-14 w-full shrink-0 text-lg"
                disabled={busy}
                onClick={closeTiePin}
              >
                {t('common.cancel')}
              </Button>
            </>
          )}
        </DialogContent>
      </Dialog>
    </>
  )
}
