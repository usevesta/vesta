/**
 * Who is looking at the home's screens. On the wall panel (and in a
 * browser) that is someone who may change settings, and nothing is
 * limited. On a phone it is whoever the home added it for: a member or a
 * guest cannot arrange the screens or change settings (the home refuses
 * them anyway), so those are not offered.
 *
 * Only the phone's shell sets it (`src/phone/`), from the role the home
 * gave the phone when it joined.
 */
import { create } from 'zustand'

import type { PhoneRole } from '@/api/generated'

interface ViewerStore {
  /** null: the wall panel, or a browser. */
  role: PhoneRole | null
}

export const useViewerStore = create<ViewerStore>()(() => ({ role: null }))

export function setViewerRole(role: PhoneRole | null): void {
  useViewerStore.setState({ role })
}

/** May arrange the screens and change the home's settings. */
export function canChangeSettings(role: PhoneRole | null): boolean {
  return role === null || role === 'admin'
}

export function useCanChangeSettings(): boolean {
  return useViewerStore((state) => canChangeSettings(state.role))
}
