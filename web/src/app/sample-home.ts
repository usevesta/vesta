/**
 * "Look around with a sample home first": the first run offers the sample
 * home (`src/demo/`) instead of the real one, on this screen only, until
 * "Set up my home". The sample lives in this screen's memory and talks to
 * nothing: its things, phones, PIN and screen are made up, and the real
 * home's connection is closed while it is shown (the live views are not
 * mounted).
 *
 * Leaving it drops what was left half done in shared screen state (an
 * edit of the sample's screen), so none of it shows up over the real home.
 * A restart always comes back to the real home's first run.
 */
import { create } from 'zustand'

import { useEditorStore } from '@/editor/editor-store'

export interface SampleHomeState {
  /** The sample home is on screen instead of the real one. */
  readonly showing: boolean
}

export const useSampleHomeStore = create<SampleHomeState>()(() => ({ showing: false }))

export function showSampleHome(): void {
  useSampleHomeStore.setState({ showing: true })
}

/** "Set up my home": back to the real home, with nothing of the sample's on screen. */
export function leaveSampleHome(): void {
  // Even mid-save: the sample's draft must never reach the real home's screen.
  useEditorStore.setState({ session: null, saving: false, addRequested: false, conflictNotice: false })
  useSampleHomeStore.setState({ showing: false })
}
