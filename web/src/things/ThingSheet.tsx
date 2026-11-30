import { useId, useState, type ReactNode, type SubmitEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { EndpointType, Room, RoomChoice } from '@/api/generated'
import { ConfirmDialog } from '@/components/ConfirmDialog'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { isIconName } from '@/lib/icons'
import type { ChangeProblem, Thing } from '@/things/api'
import {
  draftOf,
  draftProblem,
  kindChoices,
  MAX_ROOM_NAME_CHARS,
  MAX_THING_NAME_CHARS,
  problemKey,
  roomNamed,
  type PartDraft,
  type PlainKind,
  type ThingDraft,
} from '@/things/logic'
import { ThingSettings } from '@/things/ThingSettings'
import { removeThing, saveThing } from '@/things/things-store'

/** Large choices that look pressed when chosen. */
function Choice({
  pressed,
  onClick,
  children,
}: {
  pressed: boolean
  onClick: () => void
  children: ReactNode
}) {
  return (
    <Button
      type="button"
      variant={pressed ? 'default' : 'secondary'}
      aria-pressed={pressed}
      className="h-auto min-h-14 justify-start gap-2 px-4 py-2 text-left text-base whitespace-normal"
      onClick={onClick}
    >
      {children}
    </Button>
  )
}

function Field({ label, htmlFor, children }: { label: string; htmlFor: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-2">
      <label htmlFor={htmlFor} className="text-sm font-medium text-muted-foreground">
        {label}
      </label>
      {children}
    </div>
  )
}

/** "Shown as: Light · Plug · Switch", for plain on/off parts. */
function KindChoice({
  kinds,
  value,
  onChange,
}: {
  kinds: readonly PlainKind[]
  value: EndpointType
  onChange: (kind: PlainKind) => void
}) {
  const { t } = useTranslation()
  return (
    <div role="group" aria-label={t('things.kindLabel')} className="flex flex-col gap-2">
      <span className="text-sm font-medium text-muted-foreground">{t('things.kindLabel')}</span>
      <div className="grid grid-cols-3 gap-2">
        {kinds.map((kind) => (
          <Choice
            key={kind}
            pressed={value === kind}
            onClick={() => {
              onChange(kind)
            }}
          >
            <Icon name={kind} className="size-5 shrink-0" />
            {t(`things.kind.${kind}`)}
          </Choice>
        ))}
      </div>
    </div>
  )
}

function RoomPicker({
  rooms,
  value,
  onChange,
}: {
  rooms: readonly Room[]
  value: RoomChoice
  onChange: (room: RoomChoice) => void
}) {
  const { t } = useTranslation()
  const inputId = useId()
  const typed = value.kind === 'new' ? value.name : ''
  const known = value.kind === 'new' ? roomNamed(typed, rooms) : undefined

  return (
    <div role="group" aria-label={t('things.roomLabel')} className="flex flex-col gap-2">
      <span className="text-sm font-medium text-muted-foreground">{t('things.roomLabel')}</span>
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
        {rooms.map((room) => (
          <Choice
            key={room.id}
            pressed={value.kind === 'existing' && value.id === room.id}
            onClick={() => {
              onChange({ kind: 'existing', id: room.id })
            }}
          >
            <span className="min-w-0 break-words">{room.name}</span>
          </Choice>
        ))}
        <Choice
          pressed={value.kind === 'none'}
          onClick={() => {
            onChange({ kind: 'none' })
          }}
        >
          {t('things.noRoom')}
        </Choice>
        <Choice
          pressed={value.kind === 'new'}
          onClick={() => {
            if (value.kind !== 'new') onChange({ kind: 'new', name: '' })
          }}
        >
          <Icon name="add" className="size-5 shrink-0" />
          {t('things.newRoom')}
        </Choice>
      </div>
      {value.kind === 'new' && (
        <Field label={t('things.newRoomLabel')} htmlFor={inputId}>
          <Input
            id={inputId}
            autoFocus
            value={typed}
            maxLength={MAX_ROOM_NAME_CHARS}
            autoComplete="off"
            placeholder={t('things.newRoomPlaceholder')}
            className="h-14 px-4 text-lg md:text-lg"
            onChange={(event) => {
              onChange({ kind: 'new', name: event.target.value })
            }}
          />
          {known !== undefined && (
            <p className="text-sm text-pretty text-muted-foreground">{t('things.sameRoomHint', { name: known.name })}</p>
          )}
        </Field>
      )}
    </div>
  )
}

/**
 * One thing: its name (and its parts' names), the kind a plain on/off part
 * is shown as, its room, the settings its driver lets the household
 * change (each saved on its own, with the settings PIN), and "Remove from
 * your home". Saving closes the sheet at once; the list shows the change
 * while the home saves it.
 */
export function ThingSheet({ thing, rooms, onClose }: { thing: Thing; rooms: readonly Room[]; onClose: () => void }) {
  const { t } = useTranslation()
  const nameId = useId()
  const partsId = useId()
  const [draft, setDraft] = useState<ThingDraft>(() => draftOf(thing))
  const [removing, setRemoving] = useState(false)
  const problem = draftProblem(thing, draft)
  const [only] = thing.parts
  const multi = thing.parts.length > 1
  const onlyKinds = !multi && only !== undefined ? kindChoices(only) : []

  const setPart = (id: string, change: Partial<PartDraft>) => {
    setDraft((current) => {
      const part = current.parts[id]
      return part === undefined ? current : { ...current, parts: { ...current.parts, [id]: { ...part, ...change } } }
    })
  }

  const tell = (problem: ChangeProblem, name: string, failed: 'things.saveFailed' | 'things.removeFailed') => {
    toast.error(t(problemKey(problem, failed), { name }))
  }

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (problem !== null) return
    const name = draft.name.trim()
    onClose()
    void saveThing(thing, draft).then((result) => {
      if (!result.ok) tell(result.problem, name, 'things.saveFailed')
    })
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
    >
      <DialogContent className="flex max-h-[calc(100dvh-2rem)] flex-col gap-0 p-0 sm:max-w-lg">
        <form onSubmit={submit} className="flex min-h-0 flex-col">
          <DialogHeader className="border-b border-border p-4 pr-16 sm:p-6 sm:pr-16">
            <DialogTitle className="text-2xl break-words">{thing.name}</DialogTitle>
            <DialogDescription className="text-base">{t('things.sheetDescription')}</DialogDescription>
          </DialogHeader>

          <div className="flex flex-col gap-6 overflow-y-auto p-4 sm:p-6">
            <Field label={t('things.nameLabel')} htmlFor={nameId}>
              <Input
                id={nameId}
                value={draft.name}
                maxLength={MAX_THING_NAME_CHARS}
                autoComplete="off"
                aria-invalid={draft.name.trim() === '' || undefined}
                className="h-14 px-4 text-lg md:text-lg"
                onChange={(event) => {
                  setDraft((current) => ({ ...current, name: event.target.value }))
                }}
              />
            </Field>

            {only !== undefined && onlyKinds.length > 0 && (
              <KindChoice
                kinds={onlyKinds}
                value={draft.parts[only.id]?.type ?? only.type}
                onChange={(type) => {
                  setPart(only.id, { type })
                }}
              />
            )}

            {multi && (
              <div className="flex flex-col gap-4">
                <h3 id={partsId} className="text-lg font-semibold">
                  {t('things.partsTitle')}
                </h3>
                <ul aria-labelledby={partsId} className="flex flex-col gap-4">
                  {thing.parts.map((part) => {
                    const drafted = draft.parts[part.id]
                    const kinds = kindChoices(part)
                    return (
                      <li key={part.id} className="flex flex-col gap-3 rounded-xl border border-border p-3">
                        <div className="flex items-center gap-3">
                          <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-muted text-muted-foreground">
                            <Icon name={isIconName(part.type) ? part.type : 'unknown'} className="size-6" />
                          </span>
                          <Input
                            aria-label={t('things.partNameLabel', { name: part.name })}
                            value={drafted?.name ?? part.name}
                            maxLength={MAX_THING_NAME_CHARS}
                            autoComplete="off"
                            className="h-14 px-4 text-lg md:text-lg"
                            onChange={(event) => {
                              setPart(part.id, { name: event.target.value })
                            }}
                          />
                        </div>
                        {kinds.length > 0 && (
                          <KindChoice
                            kinds={kinds}
                            value={drafted?.type ?? part.type}
                            onChange={(type) => {
                              setPart(part.id, { type })
                            }}
                          />
                        )}
                      </li>
                    )
                  })}
                </ul>
              </div>
            )}

            <RoomPicker
              rooms={rooms}
              value={draft.room}
              onChange={(room) => {
                setDraft((current) => ({ ...current, room }))
              }}
            />

            {problem !== null && (
              <p role="status" className="text-base text-muted-foreground">
                {t(problem === 'name' ? 'things.nameProblem' : 'things.roomProblem')}
              </p>
            )}

            <div className="flex gap-3">
              <Button type="button" variant="secondary" className="h-auto min-h-14 flex-1 text-lg" onClick={onClose}>
                {t('common.cancel')}
              </Button>
              <Button type="submit" className="h-auto min-h-14 flex-1 text-lg" disabled={problem !== null}>
                {t('things.save')}
              </Button>
            </div>

            <ThingSettings thing={thing} />

            <Button
              type="button"
              variant="destructive"
              className="h-auto min-h-14 w-full gap-2 text-lg"
              onClick={() => {
                setRemoving(true)
              }}
            >
              <Icon name="remove" className="size-5" />
              {t('things.remove')}
            </Button>
          </div>
        </form>

        <ConfirmDialog
          open={removing}
          onOpenChange={setRemoving}
          title={t('things.removeTitle', { name: thing.name })}
          description={t('things.removeBody', { name: thing.name })}
          confirmLabel={t('things.removeConfirm')}
          confirmVariant="destructive"
          icon="remove"
          onConfirm={() => {
            const { name } = thing
            void removeThing(thing).then((result) => {
              if (result.ok) toast.success(t('things.removed', { name }))
              else tell(result.problem, name, 'things.removeFailed')
            })
            onClose()
          }}
        />
      </DialogContent>
    </Dialog>
  )
}
