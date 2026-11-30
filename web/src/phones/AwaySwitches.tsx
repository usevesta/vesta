/**
 * "Use it away from home" and "Open doors only at home", in Settings,
 * Phones (docs/architecture/away-from-home.md, sections 2 and 3). Admins
 * only, like the rest of this section; changing either takes the settings
 * PIN (the store's prompt asks for it).
 */
import { useEffect, useId } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { UseAwayChange } from '@/api/generated'
import { Button } from '@/components/ui/button'
import { changeAway, loadAway, usePhonesStore } from '@/phones/phones-store'

interface ChoiceProps {
  readonly title: string
  readonly body: string
  readonly on: boolean
  readonly onChange: (on: boolean) => void
}

function Choice({ title, body, on, onChange }: ChoiceProps) {
  const { t } = useTranslation()
  const labelId = useId()
  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-col gap-1">
        <h3 id={labelId} className="text-lg font-semibold">
          {title}
        </h3>
        <p className="text-base text-pretty text-muted-foreground">{body}</p>
      </div>
      <div role="group" aria-labelledby={labelId} className="grid grid-cols-2 gap-2">
        {[true, false].map((value) => (
          <Button
            key={String(value)}
            type="button"
            variant={on === value ? 'default' : 'secondary'}
            aria-pressed={on === value}
            className="h-auto min-h-14 text-lg"
            onClick={() => {
              if (on !== value) onChange(value)
            }}
          >
            {value ? t('things.settings.yes') : t('things.settings.no')}
          </Button>
        ))}
      </div>
    </div>
  )
}

export function AwaySwitches() {
  const { t } = useTranslation()
  const away = usePhonesStore((state) => state.away)

  useEffect(() => {
    void loadAway()
  }, [])

  // An older home, or the home did not answer: nothing to show.
  if (away === null) return null
  if (!away.offered) {
    return <p className="text-base text-muted-foreground">{t('phones.away.notOffered')}</p>
  }
  const change = (next: Omit<UseAwayChange, 'pin'>) => {
    void changeAway(next).then((outcome) => {
      if (outcome === 'failed') toast.error(t('phones.away.failed'))
      else if (outcome === 'at_home_only') toast.error(t('phones.away.atHomeOnly'))
    })
  }
  return (
    <div className="flex flex-col gap-6 rounded-xl border border-border p-4">
      <Choice
        title={t('phones.away.title')}
        body={t('phones.away.body')}
        on={away.on}
        onChange={(on) => {
          change({ on })
        }}
      />
      {away.on && (
        <Choice
          title={t('phones.away.doorsTitle')}
          body={t('phones.away.doorsBody')}
          on={away.doors_only_at_home}
          onChange={(on) => {
            change({ doors_only_at_home: on })
          }}
        />
      )}
    </div>
  )
}
