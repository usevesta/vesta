import { lazy, Suspense } from 'react'
import { useTranslation } from 'react-i18next'

import { LiveApp } from '@/app/LiveApp'
import { leaveSampleHome, showSampleHome, useSampleHomeStore } from '@/app/sample-home'
import { Toaster } from '@/components/ui/sonner'
import { demoStartsWithFirstRun, isDemoMode } from '@/demo/demo-mode'

const DEMO = isDemoMode()
const DEMO_FIRST_RUN = DEMO && demoStartsWithFirstRun()

/** The sample home is only loaded with `?demo=1`, or when the first run offers it. */
const DemoApp = lazy(() => import('@/demo/DemoApp').then((module) => ({ default: module.DemoApp })))

export default function App() {
  const { t } = useTranslation()
  const sample = useSampleHomeStore((state) => state.showing)
  let view
  if (DEMO) {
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
