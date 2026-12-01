import { useEffect, useId, useState, type SubmitEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { Phone } from '@/api/generated'
import { BusyIcon } from '@/components/BusyIcon'
import { ConfirmDialog } from '@/components/ConfirmDialog'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import type { IconName } from '@/lib/icons'
import { useNow } from '@/lib/use-now'
import { formatDay, formatWhen } from '@/phones/format'
import { Switch } from '@/components/ui/switch'
import { InvitationsList, InviteChoice } from '@/phones/Invitations'
import { loadInvitations } from '@/phones/invitations-store'
import { NoticesList } from '@/phones/NoticesBanner'
import { invitedThrough, MAX_PHONE_NAME_CHARS, roleWording, seenWording } from '@/phones/logic'
import { useInviterName } from '@/phones/use-inviter-name'
import { AwaySwitches } from '@/phones/AwaySwitches'
import { loadPhones, openAddFlow, removePhone, renamePhone, usePhonesStore } from '@/phones/phones-store'

const ROLE_ICONS: Readonly<Record<Phone['role'], IconName>> = {
  admin: 'can_change_settings',
  member: 'phone',
  guest: 'guest',
}

/** "Can change settings", "Guest until Saturday, 23:59"… */
function useRoleText(): (phone: Phone, now: Date) => string {
  const { t, i18n } = useTranslation()
  return (phone, now) => {
    const wording = roleWording(phone, now)
    if (wording.key === 'guestUntil') {
      return t('phones.role.guestUntil', { when: formatWhen(wording.until, now, i18n.language) })
    }
    return t(`phones.role.${wording.key}`)
  }
}

/** "Connected now", "Last seen 5 min ago"… */
function useSeenText(): (phone: Phone, now: Date) => string {
  const { t, i18n } = useTranslation()
  return (phone, now) => {
    const wording = seenWording(phone, now)
    switch (wording.key) {
      case 'minutes':
      case 'hours':
      case 'days':
        return t(`phones.seen.${wording.key}`, { value: wording.count })
      case 'date':
        return t('phones.seen.date', { date: formatDay(wording.date, now, i18n.language) })
      default:
        return t(`phones.seen.${wording.key}`)
    }
  }
}

/** "Remove Alex's phone?", and "Remove them too?" when it invited others. */
function RemoveDialog({ phone, onClose }: { phone: Phone | null; onClose: () => void }) {
  const { t } = useTranslation()
  const switchId = useId()
  const phones = usePhonesStore((state) => state.phones)
  const [alsoInvited, setAlsoInvited] = useState(false)
  const invited = phone === null ? [] : invitedThrough(phone, phones)

  return (
    <ConfirmDialog
      open={phone !== null}
      onOpenChange={(open) => {
        if (!open) {
          setAlsoInvited(false)
          onClose()
        }
      }}
      title={t('phones.removeTitle', { name: phone?.name ?? '' })}
      description={t('phones.removeBody')}
      confirmLabel={t('phones.remove')}
      confirmVariant="destructive"
      icon="remove"
      onConfirm={() => {
        if (phone === null) return undefined
        const { name } = phone
        // Someone who lives here: the PIN prompt opens once this closes, and reports itself.
        return removePhone(phone, invited.length > 0 && alsoInvited).then((outcome) => {
          if (outcome === 'done') toast.success(t('phones.removed', { name }))
          else if (outcome === 'failed') toast.error(t('phones.removeFailed', { name }))
        })
      }}
    >
      {phone !== null && invited.length > 0 && (
        <label
          htmlFor={switchId}
          className="flex min-h-16 cursor-pointer items-center gap-4 rounded-xl border border-border p-4 text-left"
        >
          <span className="flex-1 text-base font-medium text-pretty">
            {t('phones.removeInvited', { phone: phone.name, count: invited.length })}
          </span>
          <Switch id={switchId} size="lg" checked={alsoInvited} onCheckedChange={setAlsoInvited} />
        </label>
      )}
    </ConfirmDialog>
  )
}

function RenameDialog({ phone, onClose }: { phone: Phone; onClose: () => void }) {
  const { t } = useTranslation()
  const inputId = useId()
  const [name, setName] = useState(phone.name)
  const [busy, setBusy] = useState(false)
  const canSave = name.trim() !== '' && !busy

  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!canSave) return
    setBusy(true)
    void renamePhone(phone, name).then((outcome) => {
      setBusy(false)
      // `asking`: the PIN prompt takes it from here.
      if (outcome === 'failed') toast.error(t('phones.renameFailed'))
      else onClose()
    })
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose()
      }}
    >
      <DialogContent className="gap-6 p-6 sm:max-w-md">
        <form onSubmit={submit} className="flex flex-col gap-6">
          <DialogHeader>
            <DialogTitle className="text-2xl">{t('phones.renameTitle')}</DialogTitle>
          </DialogHeader>
          <div className="flex flex-col gap-2">
            <label htmlFor={inputId} className="text-sm font-medium text-muted-foreground">
              {t('phones.nameLabel')}
            </label>
            <Input
              id={inputId}
              value={name}
              maxLength={MAX_PHONE_NAME_CHARS}
              autoComplete="off"
              className="h-14 px-4 text-lg md:text-lg"
              onChange={(event) => {
                setName(event.target.value)
              }}
            />
          </div>
          <div className="flex gap-3">
            <Button type="button" variant="secondary" className="h-auto min-h-14 flex-1 text-lg" onClick={onClose}>
              {t('common.cancel')}
            </Button>
            <Button type="submit" className="h-auto min-h-14 flex-1 gap-2 text-lg" disabled={!canSave}>
              <BusyIcon busy={busy} className="size-5" />
              {t('phones.save')}
            </Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** The phones of this home, with "Add a phone", rename and "Remove". */
export function PhonesSection() {
  const { t } = useTranslation()
  const phones = usePhonesStore((state) => state.phones)
  const status = usePhonesStore((state) => state.status)
  const now = useNow('minute')
  const roleText = useRoleText()
  const seenText = useSeenText()
  const inviterName = useInviterName()
  const [renaming, setRenaming] = useState<Phone | null>(null)
  const [removing, setRemoving] = useState<Phone | null>(null)

  useEffect(() => {
    void loadPhones()
    void loadInvitations()
  }, [])

  return (
    <section className="flex flex-col gap-4">
      <div className="flex flex-col gap-1">
        <h2 className="text-xl font-semibold">{t('phones.title')}</h2>
        <p className="text-base text-muted-foreground">{t('phones.description')}</p>
      </div>

      <Button
        className="h-auto min-h-16 w-full gap-3 text-xl"
        onClick={() => {
          void openAddFlow()
        }}
      >
        <Icon name="add" className="size-6" />
        {t('phones.add')}
      </Button>
      <InviteChoice />
      <InvitationsList />

      {status === 'failed' && (
        <div className="flex flex-col items-center gap-3 rounded-xl border border-border p-6 text-center">
          <p className="text-lg">{t('phones.loadFailed')}</p>
          <Button
            variant="secondary"
            className="h-auto min-h-14 gap-2 px-6 text-lg"
            onClick={() => {
              void loadPhones()
            }}
          >
            <Icon name="retry" className="size-5" />
            {t('phones.retry')}
          </Button>
        </div>
      )}

      {(status === 'idle' || status === 'loading') && (
        <p role="status" className="py-6 text-center text-lg text-muted-foreground">
          {t('phones.loading')}
        </p>
      )}

      {status === 'ready' && phones.length === 0 && (
        <div className="flex flex-col items-center gap-3 rounded-xl border border-dashed border-border px-6 py-8 text-center">
          <span className="flex size-16 items-center justify-center rounded-2xl bg-muted text-muted-foreground">
            <Icon name="phone" className="size-8" />
          </span>
          <p className="text-xl font-semibold">{t('phones.emptyTitle')}</p>
          <p className="max-w-sm text-base text-pretty text-muted-foreground">{t('phones.emptyBody')}</p>
        </div>
      )}

      {status === 'ready' && phones.length > 0 && (
        <ul className="flex flex-col gap-2">
          {phones.map((phone) => (
            <li key={phone.id} className="flex items-center gap-2 rounded-xl border border-border p-3 sm:gap-3">
              <span className="relative flex size-12 shrink-0 items-center justify-center rounded-xl bg-muted text-muted-foreground">
                <Icon name={ROLE_ICONS[phone.role]} className="size-6" />
                {phone.connected && (
                  <span aria-hidden className="absolute -top-1 -right-1 size-3.5 rounded-full border-2 border-popover bg-primary" />
                )}
              </span>
              <div className="flex min-w-0 flex-1 flex-col">
                <span className="text-lg leading-snug font-medium break-words">{phone.name}</span>
                <span className="text-sm text-pretty text-muted-foreground">{roleText(phone, now)}</span>
                {phone.invited_by !== undefined && (
                  <span className="text-sm text-pretty text-muted-foreground">
                    {t('phones.invitedFrom', {
                      phone: inviterName(phone.invited_by) ?? t('phones.notices.removedPhone'),
                    })}
                  </span>
                )}
                <span className="text-sm text-muted-foreground">{seenText(phone, now)}</span>
              </div>
              <Button
                variant="ghost"
                className="size-14 shrink-0 rounded-xl"
                aria-label={t('phones.renameLabel', { name: phone.name })}
                onClick={() => {
                  setRenaming(phone)
                }}
              >
                <Icon name="rename" className="size-6" />
              </Button>
              <Button
                variant="destructive"
                className="h-auto min-h-14 min-w-14 shrink-0 rounded-xl px-4 text-base"
                aria-label={t('phones.removeLabel', { name: phone.name })}
                onClick={() => {
                  setRemoving(phone)
                }}
              >
                {/* Narrow screens: the bin alone, so the name keeps its room. */}
                <Icon name="remove" className="size-6 sm:hidden" />
                <span className="max-sm:hidden">{t('phones.remove')}</span>
              </Button>
            </li>
          ))}
        </ul>
      )}

      {renaming !== null && (
        <RenameDialog
          key={renaming.id}
          phone={renaming}
          onClose={() => {
            setRenaming(null)
          }}
        />
      )}

      <RemoveDialog
        phone={removing}
        onClose={() => {
          setRemoving(null)
        }}
      />
      <NoticesList />
      <AwaySwitches />
    </section>
  )
}
