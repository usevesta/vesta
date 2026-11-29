import { useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { Target, Widget } from '@/api/generated'
import { ConfirmDialog } from '@/components/ConfirmDialog'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Sheet, SheetClose, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { extraWidget, groupByRoom, widgetForItem, type HomeItem } from '@/editor/model'
import { SceneDialog } from '@/editor/SceneDialog'
import { isIconName, type IconName } from '@/lib/icons'
import { sceneButtonWidget, type SceneEditing, type SceneSummary } from '@/scenes/scenes'
import { EXTRA_WIDGET_TYPES, widgetMeta, type WidgetType } from '@/widgets/registry'

export interface AddSheetProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  pageTitle: string
  columns: number
  items: readonly HomeItem[]
  /** The home's list of things has arrived (else: "waiting"). */
  itemsReady: boolean
  /** Scenes that can get a button here, and saving a new one. Absent: none offered. */
  scenes?: SceneEditing
  /** Targets already shown on this page. */
  onPage: ReadonlySet<Target>
  /** Add `widget`; `name` is what the person tapped. */
  onAdd: (widget: Widget, name: string) => void
}

function ItemButton({
  icon,
  name,
  detail,
  onPage = false,
  trailing,
  onClick,
}: {
  icon: IconName
  name: string
  detail?: string
  /** Already shown on this page (it can still be added again). */
  onPage?: boolean
  /** A second control at the end of the row (e.g. remove). */
  trailing?: ReactNode
  onClick: () => void
}) {
  const { t } = useTranslation()
  return (
    <li className="flex items-center gap-1">
      <Button
        variant="ghost"
        className="h-auto min-h-16 min-w-0 flex-1 justify-start gap-4 rounded-xl px-3 py-2 text-left whitespace-normal"
        onClick={onClick}
      >
        <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-muted text-muted-foreground">
          <Icon name={icon} className="size-6" />
        </span>
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="truncate text-lg font-medium">{name}</span>
          {(detail !== undefined || onPage) && (
            <span className="flex min-w-0 flex-wrap items-center gap-x-3 text-sm text-muted-foreground">
              {detail !== undefined && <span className="max-w-full truncate">{detail}</span>}
              {onPage && (
                <span className="inline-flex shrink-0 items-center gap-1 text-primary">
                  <Icon name="check" className="size-4" />
                  {t('editor.addSheet.onPage')}
                </span>
              )}
            </span>
          )}
        </span>
        <Icon name="add" className="size-6 shrink-0 text-muted-foreground" />
      </Button>
      {trailing}
    </li>
  )
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-1">
      <h3 className="px-3 pt-4 pb-1 text-sm font-medium text-muted-foreground">{title}</h3>
      <ul className="flex flex-col gap-1">{children}</ul>
    </section>
  )
}

/**
 * Everything in the home that a tile can show, by room and with plain
 * names. Tapping one adds the right tile (picked by what it is).
 */
export function AddSheet({
  open,
  onOpenChange,
  pageTitle,
  columns,
  items,
  itemsReady,
  scenes,
  onPage,
  onAdd,
}: AddSheetProps) {
  const { t } = useTranslation()
  const [sceneDialogOpen, setSceneDialogOpen] = useState(false)
  const [removing, setRemoving] = useState<SceneSummary | null>(null)
  const addScene = (id: string, name: string) => {
    const widget = sceneButtonWidget(id, columns)
    if (widget !== null) onAdd(widget, name)
  }
  const groups = groupByRoom(items)

  // Names of tiles that show no device. One without a name here is not offered.
  const extraNames: Partial<Record<WidgetType, string>> = { 'clock-weather': t('editor.clock') }
  const extras = EXTRA_WIDGET_TYPES.flatMap((type) => {
    const name = extraNames[type]
    return name === undefined ? [] : [{ type, name }]
  })

  let things: ReactNode
  if (groups.length === 0) {
    things = (
      <div className="flex flex-col items-center gap-3 px-6 py-10 text-center">
        <span className="flex size-16 items-center justify-center rounded-2xl bg-muted text-muted-foreground">
          <Icon
            name={itemsReady ? 'home' : 'loading'}
            className={itemsReady ? 'size-8' : 'size-8 motion-safe:animate-spin'}
          />
        </span>
        <p className="text-lg font-medium">{itemsReady ? t('editor.addSheet.emptyTitle') : t('editor.addSheet.waiting')}</p>
        {itemsReady && <p className="text-base text-muted-foreground">{t('editor.addSheet.emptyBody')}</p>}
      </div>
    )
  } else {
    things = groups.map((group) => (
      <Section key={group.room?.id ?? ''} title={group.room?.name ?? t('editor.addSheet.noRoom')}>
        {group.items.map((item) => (
          <ItemButton
            key={item.target}
            icon={isIconName(item.type) ? item.type : 'unknown'}
            name={item.name}
            detail={item.partOf}
            onPage={onPage.has(item.target)}
            onClick={() => {
              const widget = widgetForItem(item, columns)
              if (widget !== null) onAdd(widget, item.name)
            }}
          />
        ))}
      </Section>
    ))
  }

  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent side="right" showCloseButton={false} className="w-full gap-0 p-0 sm:max-w-md">
        <SheetHeader className="flex-row items-start gap-3 border-b p-4 pl-6">
          <div className="flex min-w-0 flex-1 flex-col gap-1">
            <SheetTitle className="truncate text-2xl">{t('editor.addSheet.title', { page: pageTitle })}</SheetTitle>
            <SheetDescription className="text-base">{t('editor.addSheet.description')}</SheetDescription>
          </div>
          <SheetClose asChild>
            <Button variant="ghost" className="size-14 rounded-xl" aria-label={t('common.close')}>
              <Icon name="close" className="size-7" />
            </Button>
          </SheetClose>
        </SheetHeader>
        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-3 pb-[max(1.5rem,env(safe-area-inset-bottom))]">
          {things}
          {scenes !== undefined && (
            <Section title={t('editor.addSheet.scenes')}>
              {(scenes.scenes ?? []).map((scene) => (
                <ItemButton
                  key={scene.id}
                  icon={scene.icon !== undefined && isIconName(scene.icon) ? scene.icon : 'scene'}
                  name={scene.name}
                  trailing={
                    <Button
                      variant="ghost"
                      className="size-14 shrink-0 rounded-xl text-muted-foreground"
                      aria-label={t('editor.scene.remove', { name: scene.name })}
                      onClick={() => {
                        setRemoving(scene)
                      }}
                    >
                      <Icon name="remove" className="size-6" />
                    </Button>
                  }
                  onClick={() => {
                    addScene(scene.id, scene.name)
                  }}
                />
              ))}
              <ItemButton
                icon="scene"
                name={t('editor.addSheet.newScene')}
                detail={t('editor.addSheet.newSceneHint')}
                onClick={() => {
                  setSceneDialogOpen(true)
                }}
              />
            </Section>
          )}
          <Section title={t('editor.addSheet.more')}>
            {extras.map(({ type, name }) => (
              <ItemButton
                key={type}
                icon={widgetMeta[type].icon}
                name={name}
                onClick={() => {
                  const widget = extraWidget(type, columns)
                  if (widget !== null) onAdd(widget, name)
                }}
              />
            ))}
          </Section>
        </div>
      </SheetContent>
      {scenes !== undefined && (
        <SceneDialog
          open={sceneDialogOpen}
          onOpenChange={setSceneDialogOpen}
          items={items}
          capture={scenes.capture}
          onSaved={(scene, skipped) => {
            setSceneDialogOpen(false)
            const key =
              skipped === 0
                ? 'editor.scene.saved'
                : skipped === 1
                  ? 'editor.scene.savedOneSkipped'
                  : 'editor.scene.savedSomeSkipped'
            toast.success(t(key, { name: scene.name, n: skipped }))
            addScene(scene.id, scene.name)
          }}
        />
      )}
      {scenes !== undefined && (
        <ConfirmDialog
          open={removing !== null}
          onOpenChange={(next) => {
            if (!next) setRemoving(null)
          }}
          icon="remove"
          title={t('editor.scene.removeTitle', { name: removing?.name ?? '' })}
          description={t('editor.scene.removeBody')}
          confirmLabel={t('editor.scene.removeConfirm')}
          confirmVariant="destructive"
          onConfirm={() => {
            if (removing === null) return undefined
            return scenes.remove(removing.id).then((gone) => {
              if (!gone) toast.error(t('editor.scene.removeFailed'))
              return gone
            })
          }}
        />
      )}
    </Sheet>
  )
}
