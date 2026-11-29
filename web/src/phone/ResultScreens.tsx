import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import type { PhoneHome } from '@/api/generated/phone-shell'
import { canScanAgain, homeName, type FailedJoin, type GoneReason } from '@/phone/logic'
import { PhoneFrame, PrimaryButton, Problem, SecondaryButton } from '@/phone/PhoneFrame'
import { dismissJoin, removeHome, scanCode, setAdding, showHome, usePhoneStore } from '@/phone/phone-store'

/** A code (or a link from the camera app) is being used. */
export function JoiningScreen() {
  const { t } = useTranslation()
  return (
    <PhoneFrame screen="joining" icon="loading" title={t('phone.joining.title')} body={t('phone.joining.body')} />
  )
}

/** "<name> is ready", and the way to it. */
export function JoinedScreen({ home, name }: { home: string; name: string }) {
  const { t } = useTranslation()
  const busy = usePhoneStore((s) => s.busy)
  const problem = usePhoneStore((s) => s.problem)
  const showing = usePhoneStore((s) => s.state?.showing)
  const shown = homeName({ name }, t('phone.yourHome'))
  return (
    <PhoneFrame
      screen="joined"
      icon="success"
      tone="good"
      title={t('phone.joined.title', { name: shown })}
      body={t('phone.joined.body', { name: shown })}
      footer={
        <>
          <PrimaryButton busy={busy} icon="home" onClick={() => void showHome(home)}>
            {t('phone.joined.show', { name: shown })}
          </PrimaryButton>
          {/* Another home is on screen: it can stay there. */}
          {showing !== undefined && showing !== home && (
            <SecondaryButton disabled={busy} onClick={() => void dismissJoin()}>
              {t('phone.joined.later')}
            </SecondaryButton>
          )}
        </>
      }
    >
      <Problem text={problem === 'failed' ? t('phone.homes.failed') : null} />
    </PhoneFrame>
  )
}

/** Joining did not work: what happened and what to do, in plain words. */
export function JoinFailedScreen({ outcome }: { outcome: FailedJoin }) {
  const { t } = useTranslation()
  const camera = usePhoneStore((s) => s.state !== null && s.state.camera !== 'none')
  const hasHomes = usePhoneStore((s) => (s.state?.homes.length ?? 0) > 0)
  return (
    <PhoneFrame
      screen={`join-${outcome}`}
      icon="warning"
      tone="problem"
      title={t(`phone.join.${outcome}.title`)}
      body={t(`phone.join.${outcome}.body`)}
      footer={
        <>
          {camera && canScanAgain(outcome) && (
            <PrimaryButton
              icon="scan_code"
              onClick={() => {
                // The scan screen says what the camera needs, if anything.
                setAdding(true)
                void dismissJoin().then(scanCode)
              }}
            >
              {t('phone.join.scanAgain')}
            </PrimaryButton>
          )}
          <SecondaryButton
            onClick={() => {
              // Back to the home on screen, or to "Scan the code".
              if (hasHomes) setAdding(false)
              void dismissJoin()
            }}
          >
            {t('phone.back')}
          </SecondaryButton>
        </>
      }
    />
  )
}

/**
 * The home on screen let this phone go: removed, a guest's time over, or
 * this phone must be added again. The panel cannot help; the ways on are
 * here (a new code, removing the home from this phone, another home).
 */
export function GoneScreen({ reason, home }: { reason: GoneReason; home: PhoneHome }) {
  const { t } = useTranslation()
  const busy = usePhoneStore((s) => s.busy)
  const problem = usePhoneStore((s) => s.problem)
  const camera = usePhoneStore((s) => s.state !== null && s.state.camera !== 'none')
  const homes = usePhoneStore((s) => s.state?.homes)
  const [removing, setRemoving] = useState(false)
  const name = homeName(home, t('phone.yourHome'))
  const first = homes?.find((other) => other.id !== home.id)
  return (
    <PhoneFrame
      screen={`gone-${reason}`}
      icon={reason === 'add_again' ? 'phone' : 'unavailable'}
      tone="problem"
      title={t(`phone.gone.${reason}.title`, { name })}
      body={t(`phone.gone.${reason}.body`, { name })}
      footer={
        <>
          {camera && (
            <PrimaryButton
              icon="scan_code"
              disabled={busy}
              onClick={() => {
                setAdding(true)
                void scanCode()
              }}
            >
              {t('phone.gone.scan')}
            </PrimaryButton>
          )}
          {first !== undefined && (
            <SecondaryButton icon="home" disabled={busy} onClick={() => void showHome(first.id)}>
              {t('phone.gone.other')}
            </SecondaryButton>
          )}
          <SecondaryButton
            icon="remove"
            variant="destructive"
            disabled={busy}
            onClick={() => {
              setRemoving(true)
              void removeHome(home.id).finally(() => {
                setRemoving(false)
              })
            }}
          >
            {t('phone.gone.remove', { name })}
          </SecondaryButton>
        </>
      }
    >
      <Problem text={problem === 'failed' && !removing ? t('phone.homes.failed') : null} />
    </PhoneFrame>
  )
}
