import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { DoorbellOverlay } from '@/api/generated'
import { CommandButton } from '@/components/CommandButton'
import { ConfirmDialog } from '@/components/ConfirmDialog'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { useEndpointView } from '@/live/device-store'
import { countdown } from '@/live/kiosk/ambient'
import { dismissDoorbell, useKioskStore } from '@/live/kiosk/kiosk'
import { liveClient } from '@/live/live'
import { openCommand } from '@/live/sensitive'
import { useNow } from '@/lib/use-now'

/** "Closes by itself in 12 s", with a thin bar that runs down (transform only). */
function AutoClose({ until, totalSec }: { until: number; totalSec: number }) {
  const { t } = useTranslation()
  const now = useNow('second')
  const { seconds, fraction } = countdown(until, now.getTime(), totalSec)
  return (
    <div className="flex flex-col items-center gap-2" aria-live="off">
      <span aria-hidden className="block h-1 w-full max-w-sm overflow-hidden rounded-full bg-muted">
        <span
          className="block h-full origin-left rounded-full bg-muted-foreground/60 transition-transform duration-1000 ease-linear motion-reduce:transition-none"
          style={{ transform: `scaleX(${String(fraction)})` }}
        />
      </span>
      <p className="text-base text-muted-foreground tabular-nums">{t('doorbell.autoClose', { seconds })}</p>
    </div>
  )
}

export interface DoorbellOverlayViewProps {
  overlay: DoorbellOverlay
}

/**
 * Full-screen "someone is at the door": a title nobody can miss, the camera
 * (placeholder until live video lands) and two large actions. Opening the
 * door asks for confirmation and then sends the command as confirmed.
 */
export function DoorbellOverlayView({ overlay }: DoorbellOverlayViewProps) {
  const { t } = useTranslation()
  const ringing = useKioskStore((s) => s.ringing)
  const ringingUntil = useKioskStore((s) => s.ringingUntil)
  const [confirming, setConfirming] = useState(false)
  const title = useRef<HTMLHeadingElement>(null)
  // A ring that ended takes its question with it: the next ring must never
  // start on "Open the door?", one tap away from opening.
  if (!ringing && confirming) setConfirming(false)
  const doorbell = useEndpointView(overlay.doorbell_target)
  const door = useEndpointView(overlay.open_target)
  const command = door === undefined ? null : openCommand(door.endpoint)
  const doorName = door?.endpoint.name ?? t('widget.unknownDevice')

  // The confirmation stays open (busy) until the door answered.
  const openDoor = () => {
    if (door === undefined || command === null) return undefined
    return liveClient()
      .sendCommand(door.target, command, { label: doorName, confirmed: true })
      .then((outcome) => {
        if (!outcome.ok) return
        toast.success(t('door.opened', { name: doorName }))
        dismissDoorbell()
      })
  }

  return (
    <Dialog
      open={ringing}
      onOpenChange={(open) => {
        if (!open) dismissDoorbell()
      }}
    >
      <DialogContent
        showCloseButton={false}
        // Focus goes to the title, not to a button: a key pressed as the bell
        // rings must not close the overlay or open the door. Keyboards see it
        // there; screen readers say it first.
        onOpenAutoFocus={(event) => {
          event.preventDefault()
          title.current?.focus()
        }}
        // Clear of the notch, the rounded corners and the home bar on a phone.
        className="top-0 left-0 flex h-dvh w-full max-w-none translate-x-0 translate-y-0 flex-col gap-5 rounded-none bg-background pt-[max(1.25rem,env(safe-area-inset-top))] pr-[max(1.25rem,env(safe-area-inset-right))] pb-[max(1.25rem,env(safe-area-inset-bottom))] pl-[max(1.25rem,env(safe-area-inset-left))] ring-0 outline-none sm:max-w-none md:gap-6 md:pt-[max(2rem,env(safe-area-inset-top))] md:pr-[max(2rem,env(safe-area-inset-right))] md:pb-[max(2rem,env(safe-area-inset-bottom))] md:pl-[max(2rem,env(safe-area-inset-left))]"
      >
        <DialogHeader className="flex-row items-center gap-4 text-left md:gap-6">
          <span className="relative flex size-16 shrink-0 items-center justify-center md:size-20">
            <span
              aria-hidden
              className="absolute inset-0 rounded-full bg-primary opacity-0 motion-safe:animate-[ambient-halo_2.4s_ease-out_infinite]"
            />
            <span className="relative flex size-full items-center justify-center rounded-full bg-primary text-primary-foreground">
              <Icon name="doorbell" className="size-8 md:size-10" />
            </span>
          </span>
          <span className="flex min-w-0 flex-1 flex-col gap-1">
            <DialogTitle
              ref={title}
              tabIndex={-1}
              className="rounded-lg text-3xl leading-tight font-semibold text-balance outline-none focus-visible:ring-3 focus-visible:ring-ring md:text-5xl"
            >
              {t('doorbell.title')}
            </DialogTitle>
            <DialogDescription className="truncate text-lg md:text-2xl">{doorbell?.endpoint.name ?? ''}</DialogDescription>
          </span>
        </DialogHeader>

        <div className="flex min-h-32 flex-1 flex-col items-center justify-center gap-4 rounded-3xl bg-muted p-6 text-center text-muted-foreground">
          <Icon name="video_off" className="size-14 opacity-70 md:size-20" />
          <p className="text-lg text-balance md:text-xl">{t('camera.notAvailable')}</p>
        </div>

        {/* In the order they are seen, top to bottom on a phone and left to right
            on a tablet, so moving through them with a keyboard or a screen reader
            meets them in that order too. */}
        <div className="flex flex-col gap-3 sm:flex-row md:gap-4">
          <Button
            variant="secondary"
            className="h-auto min-h-16 flex-1 gap-3 rounded-2xl text-xl md:min-h-20 md:text-2xl"
            onClick={dismissDoorbell}
          >
            <Icon name="close" className="size-6 md:size-7" />
            {t('doorbell.dismiss')}
          </Button>
          {command !== null && (
            <CommandButton
              className="h-auto min-h-16 flex-1 gap-3 rounded-2xl text-xl md:min-h-20 md:text-2xl"
              disabled={door?.available !== true}
              busy={door?.pending === true}
              icon="door_open"
              iconClassName="size-6 md:size-7"
              onClick={() => {
                setConfirming(true)
              }}
            >
              {door?.pending === true ? t('door.opening') : t('doorbell.open')}
            </CommandButton>
          )}
        </div>
        {ringingUntil !== null && <AutoClose until={ringingUntil} totalSec={overlay.auto_dismiss_sec} />}

        <ConfirmDialog
          open={confirming && ringing}
          onOpenChange={setConfirming}
          icon="door"
          title={t('door.confirmTitle', { name: doorName })}
          description={t('door.confirmBody')}
          confirmLabel={t('door.confirm')}
          onConfirm={openDoor}
        />
      </DialogContent>
    </Dialog>
  )
}
