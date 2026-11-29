import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import type { PhoneHome } from '@/api/generated/phone-shell'
import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { formatWhen } from '@/phones/format'
import { homeName } from '@/phone/logic'
import { removeHome, setAdding, showHome, usePhoneStore } from '@/phone/phone-store'

/** "Someone who lives here", "Guest until Saturday, 18:00"…, as the panel's list of phones says it. */
function RoleLine({ home }: { home: PhoneHome }) {
  const { t, i18n } = useTranslation()
  let line: string
  if (home.role !== 'guest') line = t(`phones.role.${home.role}`)
  else if (home.guest_until === undefined) line = t('phones.role.guest')
  else line = t('phones.role.guestUntil', { when: formatWhen(new Date(home.guest_until), new Date(), i18n.language) })
  return <span className="truncate text-sm opacity-80">{line}</span>
}

/**
 * The phone's one addition to the home's header: which home is on screen.
 * Tapping it lists this phone's homes (tap one to show it), "Add another
 * home" and "Remove this home". Removing only affects this phone.
 */
export function HomeMenu({ home }: { home: PhoneHome }) {
  const { t } = useTranslation()
  const homes = usePhoneStore((s) => s.state?.homes)
  const busy = usePhoneStore((s) => s.busy)
  const problem = usePhoneStore((s) => s.problem)
  const [open, setOpen] = useState(false)
  const [confirm, setConfirm] = useState(false)
  const name = homeName(home, t('phone.yourHome'))

  return (
    <>
      <Button
        variant="secondary"
        className="h-14 max-w-44 min-w-14 gap-2 rounded-2xl px-3 text-base font-semibold sm:max-w-64 sm:px-4"
        aria-label={t('phone.homes.open', { name })}
        onClick={() => {
          setOpen(true)
        }}
      >
        <Icon name="home" className="size-6 shrink-0" />
        {/* Always shown: with several homes, which one is on screen must be clear at a glance. */}
        <span className="truncate">{name}</span>
        <Icon name="switch_home" className="size-5 shrink-0 text-muted-foreground" />
      </Button>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent className="flex max-h-[calc(100dvh-2rem)] flex-col gap-0 p-0 sm:max-w-lg">
          <DialogHeader className="border-b border-border p-4 pr-16 sm:p-6 sm:pr-16">
            <DialogTitle className="text-2xl">{t('phone.homes.title')}</DialogTitle>
            <DialogDescription className="text-base">{t('phone.homes.description')}</DialogDescription>
          </DialogHeader>
          <div className="flex flex-col gap-3 overflow-y-auto p-4 sm:p-6">
            <ul className="flex flex-col gap-2">
              {homes?.map((each) => {
                const current = each.id === home.id
                const label = homeName(each, t('phone.yourHome'))
                return (
                  <li key={each.id}>
                    <Button
                      variant={current ? 'default' : 'secondary'}
                      aria-current={current || undefined}
                      disabled={busy}
                      className="h-auto min-h-16 w-full justify-start gap-3 rounded-2xl px-4 py-3 text-left"
                      onClick={() => {
                        if (!current) void showHome(each.id)
                        else setOpen(false)
                      }}
                    >
                      <Icon name="home" className="size-6 shrink-0" />
                      <span className="flex min-w-0 flex-1 flex-col">
                        <span className="truncate text-lg font-semibold">{label}</span>
                        <RoleLine home={each} />
                      </span>
                      {current ? (
                        <span className="text-sm font-medium">{t('phone.homes.showing')}</span>
                      ) : (
                        <BusyIcon busy={busy} name="move_later" className="size-5" />
                      )}
                    </Button>
                  </li>
                )
              })}
            </ul>
            <Button
              variant="secondary"
              className="h-auto min-h-16 w-full gap-3 text-lg"
              disabled={busy}
              onClick={() => {
                setOpen(false)
                setAdding(true)
              }}
            >
              <Icon name="add" className="size-6" />
              {t('phone.homes.add')}
            </Button>
            <Button
              variant="destructive"
              className="h-auto min-h-16 w-full gap-3 text-lg"
              disabled={busy}
              onClick={() => {
                setConfirm(true)
              }}
            >
              <Icon name="remove" className="size-6" />
              {t('phone.homes.remove')}
            </Button>
            <p role="alert" className="min-h-6 text-base font-medium text-destructive">
              {problem === 'failed' ? t('phone.homes.failed') : null}
            </p>
          </div>
        </DialogContent>
      </Dialog>
      <AlertDialog open={confirm} onOpenChange={setConfirm}>
        <AlertDialogContent className="gap-6 p-6 data-[size=default]:max-w-md data-[size=default]:sm:max-w-md">
          <AlertDialogHeader>
            <AlertDialogTitle className="text-2xl wrap-anywhere">{t('phone.homes.removeTitle', { name })}</AlertDialogTitle>
            <AlertDialogDescription className="text-base wrap-anywhere">
              {t('phone.homes.removeBody', { name })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter className="-mx-6 -mb-6 p-6">
            <AlertDialogCancel className="h-auto min-h-14 flex-1 text-lg">{t('common.cancel')}</AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              className="h-auto min-h-14 flex-1 text-lg"
              onClick={() => {
                void removeHome(home.id).then((removed) => {
                  if (removed) setOpen(false)
                })
              }}
            >
              {t('phone.homes.removeConfirm')}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
