import { useEffect, type RefObject } from 'react'

/**
 * A screen that goes through steps (the code, "added", "choose what to
 * add"...): whenever `step` changes, focus moves to the new step's heading,
 * the element marked `data-step-heading` (give it `tabIndex={-1}`). A screen
 * reader then says where the person is, and the next Tab starts from the
 * top of the new step instead of from a button that is gone.
 *
 * `null`: nothing to move to (e.g. a step that takes the focus itself).
 */
export function useStepFocus(container: RefObject<HTMLElement | null>, step: string | null): void {
  useEffect(() => {
    if (step === null) return
    container.current?.querySelector<HTMLElement>('[data-step-heading]')?.focus()
  }, [container, step])
}
