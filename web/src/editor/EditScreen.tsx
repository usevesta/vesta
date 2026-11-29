/**
 * The screen while it is being arranged. Loaded only when someone holds a
 * tile or taps "Edit", so the wall panel's everyday screen stays small and
 * quick to start.
 */
import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { Target, Widget } from '@/api/generated'
import { HeaderButton } from '@/app/HeaderButton'
import { ConfirmDialog } from '@/components/ConfirmDialog'
import { Icon } from '@/components/Icon'
import { AppShell } from '@/components/shell/AppShell'
import { EmptyState } from '@/components/shell/EmptyState'
import type { ShellPage } from '@/components/shell/PageNav'
import { Button } from '@/components/ui/button'
import { AddSheet } from '@/editor/AddSheet'
import { ArrangeGrid } from '@/editor/ArrangeGrid'
import { useDescribeTile } from '@/editor/describe'
import {
  cancelEditing,
  clearAddRequest,
  editDraft,
  finishEditing,
  hasUnsavedChanges,
  useEditorStore,
  type EditSession,
  type SaveDashboard,
} from '@/editor/editor-store'
import { newPageId, widgetLabel, type DraftPage, type DraftWidget, type HomeItem, type MoveBy } from '@/editor/model'
import { PageNameDialog, TileNameDialog } from '@/editor/NameDialogs'
import { PagesDialog } from '@/editor/PagesDialog'
import { TileSheet } from '@/editor/TileSheet'
import { cn } from '@/lib/utils'
import type { SceneEditing } from '@/scenes/scenes'

export interface EditScreenProps {
  session: EditSession
  /** Revision of the saved dashboard now; differs from the session's when someone else saved. */
  revision: string | null
  /** The everyday tile for a widget: arranging shows the screen as it really looks. */
  renderWidget: (widget: Widget) => ReactNode
  items: readonly HomeItem[]
  itemsReady: boolean
  save: SaveDashboard
  /** Scenes that can get a button, and saving a new one. Absent: no scenes offered. */
  scenes?: SceneEditing
  banner?: ReactNode
  selectedPageId: string | null
  onSelectPage: (pageId: string) => void
}

type Dialog =
  | { readonly kind: 'none' }
  | { readonly kind: 'addPage' }
  | { readonly kind: 'renamePage'; readonly page: DraftPage }
  | { readonly kind: 'removePage'; readonly page: DraftPage }
  | { readonly kind: 'renameWidget'; readonly pageId: string; readonly entry: DraftWidget }
  | { readonly kind: 'discard' }

const NO_DIALOG: Dialog = { kind: 'none' }

/**
 * With nothing changed and nobody touching the screen for this long,
 * arranging ends by itself: a sleeve or a cleaning cloth resting on a tile
 * may have started it, and the wall panel must not stay jiggling.
 */
const IDLE_EXIT_MS = 60_000
const INPUT_EVENTS = ['pointerdown', 'pointermove', 'keydown', 'wheel', 'touchstart'] as const

/**
 * Arrange mode: the draft's pages with their real tiles, jiggling, to drag
 * into place; a tap on a tile opens its options. "Add", "Pages", "Cancel"
 * and "Done" are in the header. Nothing is saved before "Done"; other
 * screens keep showing the saved dashboard.
 */
export function EditScreen({
  session,
  revision,
  renderWidget,
  items,
  itemsReady,
  save,
  scenes,
  banner,
  selectedPageId,
  onSelectPage,
}: EditScreenProps) {
  const { t } = useTranslation()
  const saving = useEditorStore((s) => s.saving)
  const describe = useDescribeTile(scenes?.scenes)
  const [addOpen, setAddOpen] = useState(false)
  // Asked for from outside (after bringing things in from an app).
  const addRequested = useEditorStore((s) => s.addRequested)
  const [pagesOpen, setPagesOpen] = useState(false)
  const [dialog, setDialog] = useState<Dialog>(NO_DIALOG)
  // The tile whose options are shown; kept while the sheet slides away.
  const [optionsKey, setOptionsKey] = useState<string | null>(null)
  const [optionsOpen, setOptionsOpen] = useState(false)
  /** Said out loud by screen readers when a tile changed place. */
  const [announcement, setAnnouncement] = useState('')

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | null = null
    const arm = () => {
      if (timer !== null) clearTimeout(timer)
      timer = setTimeout(() => {
        // Never with changes to lose: those wait for "Done" or "Cancel".
        if (hasUnsavedChanges() || useEditorStore.getState().saving) return
        clearAddRequest()
        cancelEditing()
      }, IDLE_EXIT_MS)
    }
    for (const name of INPUT_EVENTS) window.addEventListener(name, arm, { capture: true, passive: true })
    arm()
    return () => {
      if (timer !== null) clearTimeout(timer)
      for (const name of INPUT_EVENTS) window.removeEventListener(name, arm, { capture: true })
    }
  }, [])

  useEffect(() => {
    // Screen readers only speak a live region when its text changes after it is on the page.
    const timer = setTimeout(() => {
      setAnnouncement(t('editor.hint'))
    }, 300)
    return () => {
      clearTimeout(timer)
    }
  }, [t])

  const { pages } = session.draft
  const page = pages.find((candidate) => candidate.id === selectedPageId) ?? pages[0]
  const shellPages = useMemo<ShellPage[]>(
    () => pages.map(({ id, title, icon }) => ({ id, title, icon: icon ?? 'home' })),
    [pages],
  )
  const itemsByTarget = useMemo(() => new Map<Target, HomeItem>(items.map((item) => [item.target, item])), [items])
  const describeEntry = (entry: DraftWidget) =>
    describe(entry.widget, itemsByTarget.get(entry.widget.target ?? ''), itemsReady)
  // Someone saved while this screen was being edited: saving will be refused.
  const stale = session.baseRevision !== null && revision !== null && session.baseRevision !== revision

  const closeDialog = (open: boolean) => {
    if (!open) setDialog(NO_DIALOG)
  }

  const done = () => {
    void finishEditing(save).then((outcome) => {
      switch (outcome) {
        case 'saved':
          toast.success(t('editor.saved'), { id: 'editor' })
          break
        case 'failed':
          toast.error(t('editor.saveFailed'), { id: 'editor' })
          break
        case 'conflict':
        case 'unchanged':
        case 'busy':
          // The conflict notice is shown by the screen (this one is gone).
          break
      }
    })
  }

  const cancel = () => {
    if (hasUnsavedChanges()) setDialog({ kind: 'discard' })
    else cancelEditing()
  }

  /** Say where the tile `key` is now (after a drag, the arrow keys or "Earlier" / "Later"). */
  const announceMove = (pageId: string, key: string) => {
    const widgets = useEditorStore.getState().session?.draft.pages.find((candidate) => candidate.id === pageId)?.widgets
    const index = widgets?.findIndex((entry) => entry.key === key) ?? -1
    const entry = widgets?.[index]
    if (widgets === undefined || entry === undefined) return
    setAnnouncement(
      t('editor.tile.moved', { name: describeEntry(entry).name, position: index + 1, count: widgets.length }),
    )
  }

  const removeWidget = (pageId: string, entry: DraftWidget, index: number, name: string) => {
    editDraft({ type: 'removeWidget', pageId, key: entry.key })
    toast(t('editor.tile.removed', { name }), {
      id: `removed:${entry.key}`,
      duration: 6_000,
      // Big enough to hit on a wall panel.
      classNames: { actionButton: 'h-12! rounded-lg! px-4! text-base!' },
      action: {
        label: t('editor.tile.undo'),
        onClick: () => {
          editDraft({ type: 'restoreWidget', pageId, index, widget: entry })
        },
      },
    })
  }

  let content: ReactNode
  if (page === undefined) {
    content = (
      <div className="flex h-full flex-col items-center justify-center gap-6">
        <EmptyState icon="pages" title={t('editor.noPagesTitle')} body={t('editor.noPagesBody')} />
        <Button
          className="h-auto min-h-14 gap-2 px-6 text-lg"
          disabled={saving}
          onClick={() => {
            setDialog({ kind: 'addPage' })
          }}
        >
          <Icon name="add" className="size-6" />
          {t('editor.pageList.add')}
        </Button>
      </div>
    )
  } else {
    content = (
      <ArrangeGrid
        // Another page: another set of tiles to follow.
        key={page.id}
        page={page}
        renderWidget={renderWidget}
        describeEntry={describeEntry}
        highlightKey={session.highlightKey}
        disabled={saving}
        onOptions={(entry) => {
          setOptionsKey(entry.key)
          setOptionsOpen(true)
        }}
        onRemove={(entry, index, name) => {
          removeWidget(page.id, entry, index, name)
        }}
        onAdd={() => {
          setAddOpen(true)
        }}
        onMoved={(key) => {
          announceMove(page.id, key)
        }}
      />
    )
  }

  // Smaller on a phone, where the tiles need the room.
  const editBanner = (
    <div role="status" className="px-4 pb-3 max-sm:pb-2 md:px-6">
      <div
        className={cn(
          'flex min-h-14 items-center gap-3 rounded-xl bg-card px-4 py-3 text-base max-sm:min-h-0 max-sm:gap-2 max-sm:px-3 max-sm:py-2 max-sm:text-sm',
          stale ? 'border border-destructive/50' : 'border border-dashed text-muted-foreground',
        )}
      >
        <Icon
          name={stale ? 'warning' : 'edit'}
          className={cn('size-6 shrink-0 max-sm:size-5', stale && 'text-destructive')}
        />
        <span>{stale ? t('editor.staleHint') : t('editor.hint')}</span>
      </div>
    </div>
  )

  const renamed = dialog.kind === 'renameWidget' ? dialog : null
  const optionsIndex = page?.widgets.findIndex((entry) => entry.key === optionsKey) ?? -1
  const optionsEntry = page?.widgets[optionsIndex] ?? null
  const pageDialog = dialog.kind === 'addPage' || dialog.kind === 'renamePage' ? dialog : null
  const removedPage = dialog.kind === 'removePage' ? dialog.page : null

  return (
    <>
      <AppShell
        pages={shellPages}
        activePageId={page?.id ?? null}
        onSelectPage={onSelectPage}
        compactHeader
        banner={
          <>
            {banner}
            {editBanner}
          </>
        }
        headerExtra={
          <>
            <HeaderButton
              icon="add"
              label={t('editor.add')}
              compact
              dense
              disabled={saving || page === undefined}
              onClick={() => {
                setAddOpen(true)
              }}
            />
            <HeaderButton
              icon="pages"
              label={t('editor.pages')}
              compact
              dense
              disabled={saving}
              onClick={() => {
                setPagesOpen(true)
              }}
            />
            <HeaderButton
              icon="close"
              label={t('common.cancel')}
              compact
              dense
              variant="outline"
              disabled={saving}
              onClick={cancel}
            />
            <HeaderButton
              icon="check"
              label={saving ? t('editor.saving') : t('editor.done')}
              dense
              variant="default"
              busy={saving}
              onClick={done}
            />
          </>
        }
      >
        {content}
      </AppShell>

      {page !== undefined && (
        <AddSheet
          open={addOpen || addRequested}
          onOpenChange={(open) => {
            setAddOpen(open)
            if (!open) clearAddRequest()
          }}
          pageTitle={page.title}
          columns={page.grid_columns}
          items={items}
          itemsReady={itemsReady}
          scenes={scenes}
          onPage={new Set(page.widgets.flatMap(({ widget }) => (widget.target === undefined ? [] : [widget.target])))}
          onAdd={(widget) => {
            editDraft({ type: 'addWidget', pageId: page.id, widget })
            setAddOpen(false)
            clearAddRequest()
          }}
        />
      )}

      {page !== undefined && (
        <TileSheet
          open={optionsOpen}
          onOpenChange={setOptionsOpen}
          pageId={page.id}
          columns={page.grid_columns}
          entry={optionsEntry}
          description={optionsEntry === null ? null : describeEntry(optionsEntry)}
          index={optionsIndex}
          count={page.widgets.length}
          disabled={saving}
          onMove={(by: MoveBy) => {
            if (optionsEntry === null) return
            editDraft({ type: 'moveWidget', pageId: page.id, key: optionsEntry.key, by })
            announceMove(page.id, optionsEntry.key)
          }}
          onRename={() => {
            if (optionsEntry === null) return
            setOptionsOpen(false)
            setDialog({ kind: 'renameWidget', pageId: page.id, entry: optionsEntry })
          }}
          onRemove={() => {
            if (optionsEntry === null) return
            setOptionsOpen(false)
            removeWidget(page.id, optionsEntry, optionsIndex, describeEntry(optionsEntry).name)
          }}
        />
      )}

      <div aria-live="polite" role="status" className="sr-only">
        {announcement}
      </div>

      <PagesDialog
        open={pagesOpen}
        onOpenChange={setPagesOpen}
        pages={pages}
        activePageId={page?.id ?? null}
        disabled={saving}
        onShowPage={(pageId) => {
          onSelectPage(pageId)
          setPagesOpen(false)
        }}
        onAddPage={() => {
          setDialog({ kind: 'addPage' })
        }}
        onRenamePage={(target) => {
          setDialog({ kind: 'renamePage', page: target })
        }}
        onRemovePage={(target) => {
          setDialog({ kind: 'removePage', page: target })
        }}
      />

      <PageNameDialog
        open={pageDialog !== null}
        onOpenChange={closeDialog}
        mode={pageDialog?.kind === 'renamePage' ? 'rename' : 'add'}
        title={pageDialog?.kind === 'renamePage' ? pageDialog.page.title : ''}
        icon={pageDialog?.kind === 'renamePage' ? pageDialog.page.icon : undefined}
        onSubmit={(title, icon) => {
          if (pageDialog?.kind === 'renamePage') {
            editDraft({ type: 'editPage', pageId: pageDialog.page.id, title, icon })
            return
          }
          const current = useEditorStore.getState().session
          if (current === null) return
          const id = newPageId(current.draft)
          editDraft({ type: 'addPage', id, title, icon })
          onSelectPage(id)
          setPagesOpen(false)
        }}
      />

      <TileNameDialog
        open={renamed !== null}
        onOpenChange={closeDialog}
        label={renamed === null ? '' : (widgetLabel(renamed.entry.widget) ?? '')}
        ownName={renamed === null ? undefined : describeEntry(renamed.entry).ownName}
        onRename={(label) => {
          if (renamed !== null) editDraft({ type: 'renameWidget', pageId: renamed.pageId, key: renamed.entry.key, label })
        }}
      />

      <ConfirmDialog
        open={removedPage !== null}
        onOpenChange={closeDialog}
        icon="remove"
        title={t('editor.pageList.removeTitle', { name: removedPage?.title ?? '' })}
        description={t('editor.pageList.removeBody')}
        confirmLabel={t('editor.pageList.removeConfirm')}
        confirmVariant="destructive"
        onConfirm={() => {
          if (removedPage !== null) editDraft({ type: 'removePage', pageId: removedPage.id })
        }}
      />

      <ConfirmDialog
        open={dialog.kind === 'discard'}
        onOpenChange={closeDialog}
        title={t('editor.discardTitle')}
        description={t('editor.discardBody')}
        confirmLabel={t('editor.discard')}
        cancelLabel={t('editor.keepEditing')}
        confirmVariant="destructive"
        onConfirm={cancelEditing}
      />
    </>
  )
}
