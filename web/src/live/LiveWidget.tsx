import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { Widget } from '@/api/generated'
import { widgetLabel } from '@/editor/model'
import { bindWidget, type BindingContext } from '@/live/bindings'
import { useDeviceStore, useEndpointView, useRelatedEndpointViews } from '@/live/device-store'
import { liveClient } from '@/live/live'
import { runLiveScene, useSceneStore } from '@/live/scene-store'
import { showSceneFeedback } from '@/scenes/scene-toast'
import { MissingThing } from '@/things/MissingThing'
import { isWidgetType } from '@/widgets/registry'
import { WidgetView } from '@/widgets/WidgetView'

/** One dashboard widget, bound to its endpoint's live state. */
export function LiveWidget({ widget }: { widget: Widget }) {
  const { t } = useTranslation()
  const view = useEndpointView(widget.target)
  // Only a charger tile shows other parts of its device (its meters).
  const related = useRelatedEndpointViews(widget.type === 'ev-charger' ? widget.target : undefined)
  const scenes = useSceneStore((s) => s.scenes)
  const synced = useDeviceStore((s) => s.synced)
  // The home answered and the thing is not in it (e.g. it was removed): say
  // so plainly, with nothing to tap.
  if (synced && view === undefined && widget.target !== undefined && isWidgetType(widget.type)) {
    return <MissingThing label={widgetLabel(widget)} />
  }
  const context: BindingContext = {
    send: (target, command, options) => liveClient().sendCommand(target, command, options),
    fallbackLabel: t('widget.unknownDevice'),
    onOpened: (label) => {
      toast.success(t('door.opened', { name: label }))
    },
    scenes,
    runScene: async (id, label) => {
      const outcome = await runLiveScene(id)
      showSceneFeedback(id, label, outcome)
      return outcome
    },
  }
  return <WidgetView spec={bindWidget(widget, view, context, related)} />
}
