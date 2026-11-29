import { afterEach, describe, expect, it } from 'vitest'

import type { Dashboard } from '@/api/generated'
import { leaveSampleHome, showSampleHome, useSampleHomeStore } from '@/app/sample-home'
import { requestAdd, startEditing, useEditorStore } from '@/editor/editor-store'

const SAMPLE: Dashboard = {
  schema_version: 1,
  theme: { preset: 'glass-dark', auto_dark_mode: true, touch_scale: 'large' },
  kiosk: { screensaver_timeout_sec: 120, wake_on: [] },
  pages: [{ id: 'home', title: 'Sample', grid_columns: 4, widgets: [] }],
}

afterEach(() => {
  leaveSampleHome()
})

describe('the sample home', () => {
  it('is shown only when asked for', () => {
    expect(useSampleHomeStore.getState().showing).toBe(false)
    showSampleHome()
    expect(useSampleHomeStore.getState().showing).toBe(true)
  })

  it('leaves nothing of itself behind for the real home', () => {
    showSampleHome()
    // Arranging the sample's screen, even mid-save, with "Add" requested.
    startEditing(SAMPLE, 'demo-1')
    requestAdd()
    useEditorStore.setState({ saving: true, conflictNotice: true })
    leaveSampleHome()
    expect(useSampleHomeStore.getState().showing).toBe(false)
    expect(useEditorStore.getState()).toMatchObject({ session: null, saving: false, addRequested: false, conflictNotice: false })
  })
})
