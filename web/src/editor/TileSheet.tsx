import { useTranslation } from 'react-i18next'

import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Sheet, SheetClose, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import type { TileDescription } from '@/editor/describe'
import { editDraft } from '@/editor/editor-store'
import type { DraftWidget, MoveBy } from '@/editor/model'
import { cn } from '@/lib/utils'
import { sizeOf, sizesFor } from '@/widgets/sizes'

export interface TileSheetProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  pageId: string
  columns: number
  /** The tile the sheet is about; null once it is gone from the page. */
  entry: DraftWidget | null
  description: TileDescription | null
  /** Its place on the page and how many tiles the page has. */
  index: number
  count: number
  disabled: boolean
  onMove: (by: MoveBy) => void
  onRename: () => void
  onRemove: () => void
}

const sectionTitle = 'px-1 text-sm font-medium text-muted-foreground'
const bigButton = 'h-auto min-h-16 gap-2 rounded-xl px-3 text-lg whitespace-normal'

/**
 * What can be done with one tile, with big buttons: its size, its place,
 * its name, and removing it. Opened by tapping a tile while arranging; also
 * the way to arrange without dragging (keyboard, screen reader, unsteady hands).
 */
export function TileSheet({
  open,
  onOpenChange,
  pageId,
  columns,
  entry,
  description,
  index,
  count,
  disabled,
  onMove,
  onRename,
  onRemove,
}: TileSheetProps) {
  const { t } = useTranslation()
  const name = description?.name ?? ''
  const current = entry === null ? null : sizeOf({ colSpan: entry.widget.col_span, rowSpan: entry.widget.row_span }, columns)

  return (
    <Sheet open={open && entry !== null} onOpenChange={onOpenChange}>
      <SheetContent
        side="bottom"
        showCloseButton={false}
        className="mx-auto max-h-[92dvh] w-full max-w-xl gap-0 overflow-y-auto overscroll-contain rounded-t-2xl border-x p-0"
      >
        <SheetHeader className="flex-row items-center gap-3 p-4 pl-5">
          <span
            className={cn(
              'flex size-12 shrink-0 items-center justify-center rounded-xl bg-muted text-muted-foreground',
              description?.icon === 'warning' && 'text-destructive',
            )}
          >
            <Icon name={description?.icon ?? 'unknown'} className="size-6" />
          </span>
          <div className="flex min-w-0 flex-1 flex-col">
            <SheetTitle className="truncate text-2xl">{name}</SheetTitle>
            <SheetDescription className={description?.detail === undefined ? 'sr-only' : 'truncate text-base'}>
              {description?.detail ?? t('editor.options.description')}
            </SheetDescription>
          </div>
          <SheetClose asChild>
            <Button variant="ghost" className="size-14 rounded-xl" aria-label={t('common.close')}>
              <Icon name="close" className="size-7" />
            </Button>
          </SheetClose>
        </SheetHeader>

        <div className="flex flex-col gap-5 px-4 pb-[max(1.25rem,env(safe-area-inset-bottom))]">
          <section className="flex flex-col gap-2">
            <h3 className={sectionTitle}>{t('editor.options.size')}</h3>
            <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
              {sizesFor(columns).map((size) => (
                <Button
                  key={size}
                  variant={size === current ? 'default' : 'secondary'}
                  className={bigButton}
                  aria-pressed={size === current}
                  disabled={disabled || entry === null}
                  onClick={() => {
                    if (entry !== null) editDraft({ type: 'resizeWidget', pageId, key: entry.key, size })
                  }}
                >
                  {t(`editor.size.${size}`)}
                </Button>
              ))}
            </div>
          </section>

          <section className="flex flex-col gap-2">
            <h3 className={sectionTitle}>{t('editor.options.place', { position: index + 1, count })}</h3>
            <div className="grid grid-cols-2 gap-2">
              <Button
                variant="secondary"
                className={bigButton}
                disabled={disabled || index <= 0}
                aria-label={t('editor.tile.moveEarlier', { name })}
                onClick={() => {
                  onMove(-1)
                }}
              >
                <Icon name="move_earlier" className="size-6" />
                {t('editor.options.earlier')}
              </Button>
              <Button
                variant="secondary"
                className={bigButton}
                disabled={disabled || index >= count - 1}
                aria-label={t('editor.tile.moveLater', { name })}
                onClick={() => {
                  onMove(1)
                }}
              >
                {t('editor.options.later')}
                <Icon name="move_later" className="size-6" />
              </Button>
            </div>
          </section>

          <div className="grid grid-cols-2 gap-2">
            <Button variant="secondary" className={bigButton} disabled={disabled} onClick={onRename}>
              <Icon name="rename" className="size-6" />
              {t('editor.tile.rename')}
            </Button>
            <Button variant="destructive" className={bigButton} disabled={disabled} onClick={onRemove}>
              <Icon name="remove" className="size-6" />
              {t('editor.tile.remove')}
            </Button>
          </div>
        </div>
      </SheetContent>
    </Sheet>
  )
}
