import { lazy, Suspense, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { isTauri } from '@tauri-apps/api/core'

import { LiveApp } from '@/app/LiveApp'
import { leaveSampleHome, showSampleHome, useSampleHomeStore } from '@/app/sample-home'
import { Toaster } from '@/components/ui/sonner'
import { demoStartsWithFirstRun, isDemoMode } from '@/demo/demo-mode'
import { phonePlatform } from '@/platform'

const DEMO = isDemoMode()
const DEMO_FIRST_RUN = DEMO && demoStartsWithFirstRun()

/** The phone's screens are only loaded in the app built for a phone. */
const PhoneApp = lazy(() => import('@/phone/PhoneApp').then((module) => ({ default: module.PhoneApp })))

type Phone = Awaited<ReturnType<typeof phonePlatform>>

/**
 * Whether this page runs in the app built for a phone. Answered at once in
 * a browser; in the app shell, by its first answer (the wall panel's shell
 * has no phone commands).
 */
function usePhone(): Phone | undefined {
  const [phone, setPhone] = useState<Phone | undefined>(isTauri() ? undefined : null)
  useEffect(() => {
    let current = true
    void phonePlatform().then((found) => {
      if (current) setPhone(found)
    })
    return () => {
      current = false
    }
  }, [])
  return phone
}

/** The sample home is only loaded with `?demo=1`, or when the first run offers it. */
const DemoApp = lazy(() => import('@/demo/DemoApp').then((module) => ({ default: module.DemoApp })))

export default function App() {
  const { t } = useTranslation()
  const sample = useSampleHomeStore((state) => state.showing)
  const phone = usePhone()
  let view
  if (phone === undefined) {
    view = null
  } else if (phone !== null) {
    view = (
      <Suspense fallback={null}>
        <PhoneApp phone={phone.phone} initial={phone.state} />
      </Suspense>
    )
  } else if (DEMO) {
    view = (
      <Suspense fallback={null}>
        <DemoApp firstRun={DEMO_FIRST_RUN} />
      </Suspense>
    )
  } else if (sample) {
    view = (
      <Suspense fallback={null}>
        <DemoApp onLeave={leaveSampleHome} />
      </Suspense>
    )
  } else {
    view = <LiveApp onTrySample={showSampleHome} />
  }
  return (
    <>
      {view}
      <Toaster
        position="top-center"
        closeButton={false}
        containerAriaLabel={t('common.notifications')}
        toastOptions={{ duration: 4_000 }}
      />
    </>
  )
}
