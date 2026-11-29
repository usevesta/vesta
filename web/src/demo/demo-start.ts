/**
 * What the sample home starts with, in the language the screen starts in:
 * its screen and its one scene ("Good night"), or, for the first run in
 * demo mode (`?demo=1&first_run=1`), what a new home has: an empty screen
 * and no scenes.
 */
import type { TFunction } from 'i18next'

import type { Dashboard } from '@/api/generated'
import { demoDashboard } from '@/demo/demo-home'
import { demoGoodNight, type DemoScene } from '@/demo/demo-scenes'

export interface DemoStart {
  readonly dashboard: Dashboard
  readonly scenes: readonly DemoScene[]
}

export function demoStart(t: TFunction, firstRun: boolean): DemoStart {
  const sample = demoDashboard(t)
  // A home that is not set up yet has no scenes; the sample home has its one.
  return firstRun
    ? { dashboard: { ...sample, pages: [] }, scenes: [] }
    : { dashboard: sample, scenes: [demoGoodNight(t('demo.scenes.goodNight'))] }
}
