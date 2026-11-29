/**
 * The short message after a scene ran: "done", or how many things did not
 * respond. Shared by the live app and demo mode.
 */
import i18n from 'i18next'
import { toast } from 'sonner'

import { sceneFeedback, sceneFeedbackMessage, type SceneRunOutcome } from '@/scenes/scenes'

export function showSceneFeedback(id: string, name: string, outcome: SceneRunOutcome): void {
  const feedback = sceneFeedback(outcome)
  const { key, n } = sceneFeedbackMessage(feedback)
  const text = i18n.t(key, { name, n })
  // One message per scene: pressing again replaces it instead of stacking.
  const options = { id: `scene:${id}` }
  if (feedback.kind === 'done') toast.success(text, options)
  else toast.error(text, options)
}
