import type { TFunction } from 'i18next'
import { describe, expect, it } from 'vitest'

import { DEMO_GOOD_NIGHT } from '@/demo/demo-scenes'
import { demoStart } from '@/demo/demo-start'
import { SCENE_WIDGET } from '@/scenes/scenes'

const t = ((key: string) => key) as unknown as TFunction

describe('what the sample home starts with', () => {
  it('is the sample screen and its scene, as the first run offers it', () => {
    const start = demoStart(t, false)
    expect(start.dashboard.pages.length).toBeGreaterThan(0)
    expect(start.scenes.map((scene) => scene.id)).toEqual([DEMO_GOOD_NIGHT])
  })

  it('is an empty screen and no scenes for the first run in demo mode, like a new home', () => {
    const start = demoStart(t, true)
    expect(start.dashboard.pages).toEqual([])
    expect(start.scenes).toEqual([])
    // The look is the sample's.
    expect(start.dashboard.theme).toEqual(demoStart(t, false).dashboard.theme)
  })

  it('has no scene buttons on a screen without scenes', () => {
    const widgets = demoStart(t, true).dashboard.pages.flatMap((page) => page.widgets)
    expect(widgets.some((widget) => widget.type === SCENE_WIDGET)).toBe(false)
  })
})
