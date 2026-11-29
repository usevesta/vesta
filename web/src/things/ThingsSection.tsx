import { useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'

import type { DeviceId } from '@/api/generated'
import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { groupThings, thingIcon, visibleThings, type ThingView } from '@/things/logic'
import { ThingSheet } from '@/things/ThingSheet'
import { useThingsStore } from '@/things/things-store'

/** One thing in the list: a big button that opens its sheet. */
function ThingRow({ thing, onOpen }: { thing: ThingView; onOpen: () => void }) {
  const { t } = useTranslation()
  const parts = thing.parts.length > 1 ? thing.parts.map((part) => part.name).join(' · ') : null
  return (
    <Button
      variant="secondary"
      className="h-auto min-h-16 w-full justify-start gap-4 px-4 py-3 text-left whitespace-normal"
      aria-label={t('things.open', { name: thing.name })}
      aria-busy={thing.saving || undefined}
      disabled={thing.saving}
      onClick={onOpen}
    >
      <span className="flex size-12 shrink-0 items-center justify-center rounded-xl bg-background text-muted-foreground">
        <Icon name={thingIcon(thing)} className="size-6" />
      </span>
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="text-lg leading-snug font-medium break-words">{thing.name}</span>
        {parts !== null && (
          <span className="text-sm font-normal break-words text-muted-foreground">{parts}</span>
        )}
        <span className="inline-flex items-center gap-1.5 text-sm font-normal text-muted-foreground">
          {thing.saving ? (
            <>
              <BusyIcon busy className="size-4" />
              {t('things.saving')}
            </>
          ) : thing.online ? (
            t('things.responding')
          ) : (
            <>
              <Icon name="unavailable" className="size-4" />
              {t('things.notResponding')}
            </>
          )}
        </span>
      </span>
      <Icon name="rename" className="size-6 shrink-0 text-muted-foreground" />
    </Button>
  )
}

/**
 * "Things in your home" in the settings: every thing of the home, grouped
 * by room, with whether it is responding. A tap opens its sheet: rename it
 * (and its parts), choose its room, or take it out of the home.
 */
export function ThingsSection() {
  const { t } = useTranslation()
  const home = useThingsStore((state) => state.home)
  const pending = useThingsStore((state) => state.pending)
  const [open, setOpen] = useState<DeviceId | null>(null)
  const views = useMemo(() => visibleThings(home.things, pending), [home.things, pending])
  const groups = useMemo(() => groupThings(views), [views])
  // Gone meanwhile (removed from another screen): the sheet closes.
  const editing = open === null ? undefined : home.things.find((thing) => thing.id === open)

  return (
    <section className="flex flex-col gap-4">
      <div className="flex flex-col gap-1">
        <h2 className="text-xl font-semibold">{t('things.title')}</h2>
        <p className="text-base text-muted-foreground">{t('things.description')}</p>
      </div>

      {!home.ready && (
        <p role="status" className="py-6 text-center text-lg text-muted-foreground">
          {t('things.loading')}
        </p>
      )}

      {home.ready && views.length === 0 && (
        <div className="flex flex-col items-center gap-3 rounded-xl border border-dashed border-border px-6 py-8 text-center">
          <span className="flex size-16 items-center justify-center rounded-2xl bg-muted text-muted-foreground">
            <Icon name="home" className="size-8" />
          </span>
          <p className="text-xl font-semibold">{t('things.emptyTitle')}</p>
          <p className="max-w-sm text-base text-pretty text-muted-foreground">{t('things.emptyBody')}</p>
        </div>
      )}

      {groups.map((group) => (
        <div key={group.room?.id ?? ''} className="flex flex-col gap-2">
          <h3 className="text-sm font-medium text-muted-foreground">{group.room?.name ?? t('things.noRoom')}</h3>
          <ul className="flex flex-col gap-2">
            {group.things.map((thing) => (
              <li key={thing.id}>
                <ThingRow
                  thing={thing}
                  onOpen={() => {
                    setOpen(thing.id)
                  }}
                />
              </li>
            ))}
          </ul>
        </div>
      ))}

      {editing !== undefined && (
        <ThingSheet
          key={editing.id}
          thing={editing}
          rooms={home.rooms}
          onClose={() => {
            setOpen(null)
          }}
        />
      )}
    </section>
  )
}
