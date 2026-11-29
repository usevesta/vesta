import { useTranslation } from 'react-i18next'

import type { Widget } from '@/api/generated'
import { widgetLabel, type HomeItem } from '@/editor/model'
import { isIconName, type IconName } from '@/lib/icons'
import { sceneIdOf, SCENE_WIDGET, type SceneSummary } from '@/scenes/scenes'
import { isWidgetType, widgetMeta } from '@/widgets/registry'

export interface TileDescription {
  /** What the tile is called on the screen. */
  readonly name: string
  /** The name it shows without a custom one; undefined when it shows none (the clock). */
  readonly ownName: string | undefined
  /** Second line: the original name under a custom one, or why it cannot be found. */
  readonly detail?: string
  readonly icon: IconName
}

/**
 * How the editor names a tile, without ever showing ids or types. `scenes`:
 * the home's scenes, to name their buttons (null while not loaded yet).
 */
export function useDescribeTile(
  scenes?: readonly SceneSummary[] | null,
): (widget: Widget, item: HomeItem | undefined, itemsReady: boolean) => TileDescription {
  const { t } = useTranslation()
  return (widget, item, itemsReady) => {
    const label = widgetLabel(widget)
    if (!isWidgetType(widget.type)) {
      // A tile from a newer version of the app: it can still be moved or removed.
      return { name: label ?? t('editor.unknownTile'), ownName: undefined, detail: t('unknownWidget.body'), icon: 'unknown' }
    }
    const meta = widgetMeta[widget.type]
    if (widget.type === SCENE_WIDGET) {
      // A scene's button: called like the scene, unless it has a name of its own.
      const id = sceneIdOf(widget)
      const scene = scenes?.find((known) => known.id === id)
      const missing = scenes != null && scene === undefined
      let detail: string | undefined
      if (missing) detail = t('scene.missing')
      else if (label !== undefined && scene !== undefined && label !== scene.name) detail = scene.name
      return {
        name: label ?? scene?.name ?? t('editor.scene.tile'),
        ownName: scene?.name ?? t('editor.scene.tile'),
        detail,
        icon: missing ? 'warning' : meta.icon,
      }
    }
    if (widget.target === undefined) {
      // A tile that shows no device: the clock. Its label is a place name.
      return { name: t('editor.clock'), ownName: undefined, detail: label, icon: meta.icon }
    }
    const missing = item === undefined && itemsReady
    let detail: string | undefined
    if (missing) detail = t('editor.notFound')
    else if (label !== undefined && item !== undefined && label !== item.name) detail = item.name
    return {
      name: label ?? item?.name ?? t('editor.unnamed'),
      ownName: item?.name,
      detail,
      icon: missing ? 'warning' : item !== undefined && isIconName(item.type) ? item.type : meta.icon,
    }
  }
}
