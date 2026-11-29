import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { PhoneFrame, PrimaryButton, Problem, SecondaryButton } from '@/phone/PhoneFrame'
import {
  cancelScan,
  checkCamera,
  openCameraSettings,
  scanCode,
  setAdding,
  usePhoneStore,
} from '@/phone/phone-store'

/**
 * While the camera reads the code: the camera shows behind the page (the
 * app's own scanner, or the system's in its "windowed" mode: the same
 * either way), so the page turns see-through and only keeps a frame to aim
 * with, a hint and "Cancel" (`html[data-scanning]` in `index.css`).
 */
export function Viewfinder() {
  const { t } = useTranslation()
  useEffect(() => {
    const root = document.documentElement
    root.dataset.scanning = 'true'
    return () => {
      delete root.dataset.scanning
    }
  }, [])
  return (
    <div className="flex h-dvh w-full flex-col justify-between pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] text-foreground">
      <p
        role="status"
        className="mx-4 mt-4 rounded-2xl bg-background/85 px-4 py-3 text-center text-lg font-medium text-balance"
      >
        {t('phone.scan.pointAt')}
      </p>
      <div aria-hidden className="mx-auto aspect-square w-2/3 max-w-80 rounded-4xl border-4 border-primary-foreground/90" />
      <div className="mx-4 mb-4">
        <Button
          variant="secondary"
          className="h-auto min-h-16 w-full text-xl"
          onClick={() => {
            void cancelScan()
          }}
        >
          {t('phone.scan.cancel')}
        </Button>
      </div>
    </div>
  )
}

/**
 * "Scan the code on your wall panel": the first screen of a phone with no
 * home yet, and "Add another home". Says where the code is in one sentence,
 * asks for the camera in plain words before the phone's own question, and
 * shows the way to the phone's settings after a "no".
 */
export function ScanScreen() {
  const { t } = useTranslation()
  const state = usePhoneStore((s) => s.state)
  const adding = usePhoneStore((s) => s.adding)
  const camera = usePhoneStore((s) => s.camera)
  const problem = usePhoneStore((s) => s.problem)
  const hasCamera = state !== null && state.camera !== 'none'
  const hasHomes = (state?.homes.length ?? 0) > 0

  // Once the store follows the shell (its effect runs after this screen's),
  // and again whenever the person comes back to the app: from the phone's
  // settings after turning the camera on, Android answers "opened" at once,
  // long before they are back.
  const ready = usePhoneStore((s) => s.platform !== null)
  useEffect(() => {
    if (!ready) return
    void checkCamera()
    const onVisible = () => {
      if (document.visibilityState === 'visible') void checkCamera()
    }
    document.addEventListener('visibilitychange', onVisible)
    window.addEventListener('focus', onVisible)
    return () => {
      document.removeEventListener('visibilitychange', onVisible)
      window.removeEventListener('focus', onVisible)
    }
  }, [ready])

  const back =
    adding && hasHomes
      ? () => {
          setAdding(false)
        }
      : undefined
  let note: string | null = null
  if (!hasCamera) note = t('phone.scan.noCamera')
  else if (camera === 'refused') note = t('phone.scan.cameraOffBody')
  else if (camera === 'ask') note = t('phone.scan.cameraAskBody')

  return (
    <PhoneFrame
      screen={`scan-${String(camera)}`}
      icon={camera === 'refused' ? 'camera_off' : 'scan_code'}
      tone={camera === 'refused' ? 'problem' : 'calm'}
      title={adding ? t('phone.scan.addTitle') : t('phone.scan.title')}
      body={t('phone.scan.body')}
      onBack={back}
      footer={
        hasCamera ? (
          camera === 'refused' ? (
            <>
              <PrimaryButton icon="settings" onClick={() => void openCameraSettings()}>
                {t('phone.scan.openSettings')}
              </PrimaryButton>
              <SecondaryButton icon="retry" onClick={() => void scanCode()}>
                {t('phone.join.scanAgain')}
              </SecondaryButton>
            </>
          ) : (
            <PrimaryButton icon="scan_code" onClick={() => void scanCode()}>
              {t('phone.scan.start')}
            </PrimaryButton>
          )
        ) : undefined
      }
    >
      <div className="flex flex-col gap-4">
        {camera === 'refused' && <p className="text-xl font-semibold">{t('phone.scan.cameraOffTitle')}</p>}
        {note !== null && <p className="text-lg text-pretty text-muted-foreground">{note}</p>}
        {hasCamera && camera !== 'refused' && (
          <p className="flex items-center gap-2 text-lg text-muted-foreground">
            <Icon name="info" className="size-5 shrink-0" />
            {t('phone.scan.cameraWhy')}
          </p>
        )}
        {state?.dev_join === true && (
          <p className="rounded-2xl border border-dashed border-border px-4 py-3 text-base text-muted-foreground">
            {t('phone.scan.devHint')}
          </p>
        )}
        <Problem text={problem === 'scan_failed' ? t('phone.scan.failed') : null} />
      </div>
    </PhoneFrame>
  )
}
