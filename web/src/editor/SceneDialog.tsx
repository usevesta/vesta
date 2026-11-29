import { useId, useState, type SubmitEvent } from 'react'
import { useTranslation } from 'react-i18next'

import type { Target } from '@/api/generated'
import { CommandButton } from '@/components/CommandButton'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { groupByRoom, type HomeItem } from '@/editor/model'
import { isIconName } from '@/lib/icons'
import { cn } from '@/lib/utils'
import {
  canBeInScene,
  MAX_SCENE_NAME_CHARS,
  type CaptureOutcome,
  type SceneEditing,
  type SceneSummary,
} from '@/scenes/scenes'

export interface SceneDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** Everything in the home; only what a scene can hold is offered. */
  items: readonly HomeItem[]
  capture: SceneEditing['capture']
  /** The scene was saved; `skipped` chosen things were left out. */
  onSaved: (scene: SceneSummary, skipped: number) => void
}

type Problem = Extract<CaptureOutcome, { ok: false }>['reason']

function SceneForm({ items, capture, onSaved, onCancel }: Omit<SceneDialogProps, 'open' | 'onOpenChange'> & { onCancel: () => void }) {
  const { t } = useTranslation()
  const inputId = useId()
  const [name, setName] = useState('')
  const [chosen, setChosen] = useState<ReadonlySet<Target>>(new Set())
  const [saving, setSaving] = useState(false)
  const [problem, setProblem] = useState<Problem | null>(null)

  const groups = groupByRoom(items.filter(canBeInScene))
  const canSubmit = name.trim() !== '' && chosen.size > 0 && !saving

  const toggle = (target: Target) => {
    setProblem(null)
    setChosen((current) => {
      const next = new Set(current)
      if (!next.delete(target)) next.add(target)
      return next
    })
  }

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!canSubmit) return
    setSaving(true)
    setProblem(null)
    // In the order the home lists them, whatever order they were ticked in.
    const targets = items.filter((item) => chosen.has(item.target)).map((item) => item.target)
    void capture(name.trim(), targets).then((outcome) => {
      setSaving(false)
      if (outcome.ok) onSaved(outcome.scene, outcome.skipped)
      else setProblem(outcome.reason)
    })
  }

  return (
    <form onSubmit={submit} className="flex min-h-0 flex-col gap-5">
      <DialogHeader>
        <DialogTitle className="text-2xl">{t('editor.scene.title')}</DialogTitle>
        <DialogDescription className="text-base">{t('editor.scene.description')}</DialogDescription>
      </DialogHeader>
      <div className="flex flex-col gap-2">
        <label htmlFor={inputId} className="text-sm font-medium text-muted-foreground">
          {t('editor.scene.name')}
        </label>
        <Input
          id={inputId}
          value={name}
          placeholder={t('editor.scene.namePlaceholder')}
          maxLength={MAX_SCENE_NAME_CHARS}
          autoComplete="off"
          enterKeyHint="done"
          className="h-14 rounded-xl px-4 text-lg md:text-lg"
          onChange={(event) => {
            setName(event.target.value)
          }}
        />
      </div>
      <div className="-mx-2 flex max-h-[40vh] min-h-0 flex-col overflow-y-auto overscroll-contain px-2">
        {groups.length === 0 && <p className="py-4 text-base text-muted-foreground">{t('editor.scene.empty')}</p>}
        {groups.map((group) => (
          <section key={group.room?.id ?? ''} className="flex flex-col gap-1">
            <h3 className="px-1 pt-3 pb-1 text-sm font-medium text-muted-foreground">
              {group.room?.name ?? t('editor.addSheet.noRoom')}
            </h3>
            <ul className="flex flex-col gap-1">
              {group.items.map((item) => {
                const checked = chosen.has(item.target)
                return (
                  <li key={item.target}>
                    <Button
                      type="button"
                      variant="ghost"
                      role="checkbox"
                      aria-checked={checked}
                      disabled={saving}
                      className="h-auto min-h-14 w-full justify-start gap-4 rounded-xl px-3 py-2 text-left whitespace-normal"
                      onClick={() => {
                        toggle(item.target)
                      }}
                    >
                      <span
                        className={cn(
                          'flex size-8 shrink-0 items-center justify-center rounded-lg border-2',
                          checked ? 'border-primary bg-primary text-primary-foreground' : 'border-border text-transparent',
                        )}
                      >
                        <Icon name="check" className="size-5" />
                      </span>
                      <Icon
                        name={isIconName(item.type) ? item.type : 'unknown'}
                        className="size-6 shrink-0 text-muted-foreground"
                      />
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="truncate text-lg font-medium">{item.name}</span>
                        {item.partOf !== undefined && (
                          <span className="truncate text-sm text-muted-foreground">{item.partOf}</span>
                        )}
                      </span>
                    </Button>
                  </li>
                )
              })}
            </ul>
          </section>
        ))}
      </div>
      {problem !== null && (
        <p role="alert" className="flex items-start gap-2 text-base text-destructive">
          <Icon name="warning" className="mt-0.5 size-5 shrink-0" />
          {t(`editor.scene.${problem}`)}
        </p>
      )}
      <div className="flex gap-3">
        <Button type="button" variant="outline" className="h-auto min-h-14 flex-1 text-lg" disabled={saving} onClick={onCancel}>
          {t('common.cancel')}
        </Button>
        <CommandButton type="submit" className="h-auto min-h-14 flex-[2] text-lg" disabled={!canSubmit} busy={saving}>
          {saving ? t('editor.scene.saving') : t('editor.scene.save')}
        </CommandButton>
      </div>
    </form>
  )
}

/**
 * A new scene: a name, and ticks on the lights, plugs, fans and blinds it
 * should set. "Save how they are now" asks the home to remember how the
 * ticked things are at this moment; nobody types what each one should do.
 */
export function SceneDialog({ open, onOpenChange, items, capture, onSaved }: SceneDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[90dvh] gap-6 p-6 sm:max-w-lg" showCloseButton={false}>
        {open && (
          <SceneForm
            items={items}
            capture={capture}
            onSaved={onSaved}
            onCancel={() => {
              onOpenChange(false)
            }}
          />
        )}
      </DialogContent>
    </Dialog>
  )
}
