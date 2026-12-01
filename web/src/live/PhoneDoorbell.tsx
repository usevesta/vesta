import { useEffect, useId, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import type { DoorbellOverlay } from '@/api/generated'
import { CommandButton } from '@/components/CommandButton'
import { ConfirmDialog } from '@/components/ConfirmDialog'
import { Icon } from '@/components/Icon'
import { useEndpointView } from '@/live/device-store'
import { countdown } from '@/live/kiosk/ambient'
import { liveClient } from '@/live/live'
import {
  dismissPhoneDoorbell,
  formatRingTime,
  openLinkedDoor,
  ringShowing,
  startPhoneDoorbell,
  usePhoneDoorbellStore,
  type PhoneRing,
} from '@/live/phone-doorbell'
import { openCommand } from '@/live/sensitive'
import { useNow } from '@/lib/use-now'

export interface PhoneDoorbellProps {
  overlay: DoorbellOverlay
  /** Called as the notice shows, to get the person's attention (the phone vibrates). */
  onRing?: () => void
}

/**
 * The doorbell on a phone with VESTA on screen (`phone-doorbell.ts`): a
 * sheet at the bottom of the screen, in reach of a thumb and clear of the
 * messages at the top. Tapping it closes it. The door linked to the
 * doorbell opens as from its tile: "Open the door?", then the phone's own
 * face or fingerprint check, and the home's rules (from away, "Open doors
 * only at home"); a refusal says why and leaves the sheet up. Focus stays
 * where it was: a ring never takes the person's typing or taps; screen
 * readers hear it at once.
 */
export function PhoneDoorbell({ overlay, onRing }: PhoneDoorbellProps) {
  const ring = usePhoneDoorbellStore((s) => s.ring)
  const { doorbell_target: doorbellTarget, auto_dismiss_sec: autoDismissSec } = overlay

  // The latest `onRing`, without starting over (which would close the sheet).
  const ringing = useRef(onRing)
  useEffect(() => {
    ringing.current = onRing
  }, [onRing])
  // Started again only when what it follows changes, not on every edit of
  // the dashboard (that would close the sheet mid-ring).
  useEffect(
    () =>
      startPhoneDoorbell({ doorbell_target: doorbellTarget, auto_dismiss_sec: autoDismissSec }, liveClient(), {
        onRing: () => {
          ringing.current?.()
        },
      }),
    [doorbellTarget, autoDismissSec],
  )

  if (ring === null) return null
  // Above the page and any dialog already open; a dialog it opens itself
  // comes later and goes above it.
  return createPortal(<RingNotice key={ring.visit} overlay={overlay} ring={ring} />, document.body)
}

/** The sheet itself, for one visit to the door (its clock ticks every second). */
function RingNotice({ overlay, ring }: { overlay: DoorbellOverlay; ring: PhoneRing }) {
  const { t, i18n } = useTranslation()
  const now = useNow('second')
  const [confirming, setConfirming] = useState(false)
  const titleId = useId()
  const doorbell = useEndpointView(overlay.doorbell_target)
  const door = useEndpointView(overlay.open_target)

  const showing = ringShowing(ring, now.getTime())
  // A ring that ran out takes its question with it.
  if (!showing && confirming) setConfirming(false)
  if (!showing) return null

  const command = door === undefined ? null : openCommand(door.endpoint)
  const doorName = door?.endpoint.name ?? t('widget.unknownDevice')
  const doorbellName = doorbell?.endpoint.name
  const time = formatRingTime(ring.at, i18n.language)

  // The question stays open (busy) until the door answered.
  const openDoor = () => {
    if (door === undefined || command === null) return undefined
    return openLinkedDoor(liveClient(), { target: door.target, command, name: doorName }).then((outcome) => {
      if (outcome.ok) toast.success(t('door.opened', { name: doorName }))
    })
  }

  return (
    <div className="pointer-events-none fixed inset-x-0 bottom-0 z-50 flex justify-center">
      <section
        aria-labelledby={titleId}
        className="glass-surface pointer-events-auto relative w-full max-w-lg animate-in overflow-hidden rounded-t-3xl border-x border-t bg-card pr-[env(safe-area-inset-right)] pb-[env(safe-area-inset-bottom)] pl-[env(safe-area-inset-left)] text-card-foreground shadow-2xl duration-300 fade-in slide-in-from-bottom-8 motion-reduce:animate-none"
      >
        {/* What screen readers say at once; the sheet itself is read in place. */}
        <p role="alert" className="sr-only">
          {[t('doorbell.phoneTitle'), doorbellName, time].filter(Boolean).join(', ')}
          {ring.until !== null && `. ${t('doorbell.autoClose', { seconds: overlay.auto_dismiss_sec })}`}
        </p>

        {ring.until !== null && (
          // Runs down until the sheet closes by itself (transform only).
          <span aria-hidden className="absolute inset-x-0 top-0 block h-1 overflow-hidden bg-muted">
            <span
              className="block h-full origin-left bg-muted-foreground/60 transition-transform duration-1000 ease-linear motion-reduce:transition-none"
              style={{
                transform: `scaleX(${String(countdown(ring.until, now.getTime(), overlay.auto_dismiss_sec).fraction)})`,
              }}
            />
          </span>
        )}

        <button
          type="button"
          onClick={dismissPhoneDoorbell}
          className="flex min-h-20 w-full items-center gap-4 rounded-t-3xl px-5 pt-5 pb-4 text-left outline-none focus-visible:ring-3 focus-visible:ring-ring focus-visible:ring-inset"
        >
          <span className="relative flex size-14 shrink-0 items-center justify-center">
            <span
              aria-hidden
              className="absolute inset-0 rounded-full bg-primary opacity-0 motion-safe:animate-[ambient-halo_2.4s_ease-out_infinite]"
            />
            <span className="relative flex size-full items-center justify-center rounded-full bg-primary text-primary-foreground">
              <Icon name="doorbell" className="size-7" />
            </span>
          </span>
          <span className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span id={titleId} className="text-xl leading-snug font-semibold text-balance">
              {t('doorbell.phoneTitle')}
            </span>
            <span className="truncate text-base text-muted-foreground">
              {doorbellName !== undefined && `${doorbellName} · `}
              <time dateTime={new Date(ring.at).toISOString()} className="tabular-nums">
                {time}
              </time>
            </span>
          </span>
          <Icon name="close" className="size-6 shrink-0 text-muted-foreground" />
          <span className="sr-only">{t('doorbell.dismiss')}</span>
        </button>

        {command !== null && (
          <div className="px-5 pb-5">
            <CommandButton
              className="h-auto min-h-14 w-full gap-3 rounded-2xl text-lg"
              disabled={door?.available !== true}
              busy={door?.pending === true}
              icon="door_open"
              iconClassName="size-6"
              onClick={() => {
                setConfirming(true)
              }}
            >
              {door?.pending === true ? t('door.opening') : t('doorbell.open')}
            </CommandButton>
          </div>
        )}
      </section>

      <ConfirmDialog
        open={confirming}
        onOpenChange={setConfirming}
        icon="door"
        title={t('door.confirmTitle', { name: doorName })}
        description={t('door.confirmBody')}
        confirmLabel={t('door.confirm')}
        onConfirm={openDoor}
      />
    </div>
  )
}
