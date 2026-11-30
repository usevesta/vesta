/**
 * What the household must see about phones and invitations, on the main
 * screen of the panel (and of an admin's phone), until someone there taps
 * "Seen" (`docs/architecture/invitations.md`, section 1, "What the others
 * are told"). "Seen" is this screen's own: it never clears another's. A
 * phone waiting to be let in stays until someone decides.
 */
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import type { Notice } from '@/api/generated'
import { useCanChangeSettings } from '@/app/viewer'
import { BusyIcon } from '@/components/BusyIcon'
import { Icon } from '@/components/Icon'
import { Button } from '@/components/ui/button'
import { useNow } from '@/lib/use-now'
import { formatWhen } from '@/phones/format'
import { AnsweredInvitation } from '@/phones/Invitations'
import { answeredInvitations, loadNotices, seeNotices, useInvitationsStore, watchNotices } from '@/phones/invitations-store'
import { loadPhones, usePhonesStore } from '@/phones/phones-store'
import { useInviterName } from '@/phones/use-inviter-name'
import { useSetupStore } from '@/setup/setup-store'

/** What a notice says, and who did it ("From Alex's phone") when that adds something. */
function useNoticeWords(): (notice: Notice) => { text: string; by: string | null } | null {
  const { t } = useTranslation()
  const inviterName = useInviterName()
  const homeName = useSetupStore((state) => state.home?.name ?? null)
  return (notice) => {
    const name = notice.invitation?.name ?? ''
    const who = notice.by === undefined ? null : inviterName(notice.by)
    const by = who === null ? null : t('phones.notices.from', { phone: who })
    switch (notice.kind) {
      case 'invitation_made':
        return { text: who === null ? t('phones.notices.madeSomewhere', { name }) : t('phones.notices.made', { name, phone: who }), by: null }
      case 'invitation_answered':
        return { text: t('phones.letIn.answeredTitle', { name }), by: null }
      case 'invitation_tried_again':
        return { text: t('phones.notices.triedAgain', { name }), by: null }
      case 'invitation_let_in':
        return { text: t('phones.notices.letIn', { name, home: homeName ?? t('phones.letIn.thisHome') }), by }
      case 'invitation_not_let_in':
        return { text: t('phones.notices.notLetIn', { name }), by }
      case 'invitation_ended':
        return {
          text: notice.invitation?.reason === 'not_let_in_in_time' ? t('phones.notices.endedWaiting', { name }) : t('phones.notices.ended', { name }),
          by: null,
        }
      case 'invitation_cancelled':
        switch (notice.invitation?.reason) {
          case 'inviter_removed':
            return { text: t('phones.notices.cancelledRemoved', { name }), by: null }
          case 'away_off':
            return { text: t('phones.notices.cancelledAwayOff', { name }), by: null }
          default:
            return { text: t('phones.notices.cancelled', { name }), by }
        }
      case 'invitations_lost':
        return { text: t('phones.notices.lost'), by: null }
      case 'notices_missed':
        return { text: t('phones.notices.missed'), by: null }
      case 'used_away':
        return notice.phone === undefined ? null : { text: t('phones.notices.usedAway', { name: notice.phone.name }), by: null }
      default:
        // Not something the home keeps as a notice.
        return null
    }
  }
}

export function NoticeLine({ notice }: { notice: Notice }) {
  const { i18n } = useTranslation()
  const now = useNow('minute')
  const words = useNoticeWords()(notice)
  if (words === null) return null
  const at = formatWhen(new Date(notice.at), now, i18n.language)
  return (
    <li className="flex flex-col gap-0.5">
      <span className="text-lg leading-snug font-medium text-pretty">{words.text}</span>
      <span className="text-sm text-muted-foreground">{words.by === null ? at : `${words.by} · ${at}`}</span>
    </li>
  )
}

function Banner() {
  const { t } = useTranslation()
  const wordsOf = useNoticeWords()
  const notices = useInvitationsStore((state) => state.notices)
  const invitations = useInvitationsStore((state) => state.invitations)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    // "From Alex's phone" needs the list of phones.
    if (usePhonesStore.getState().status === 'idle') void loadPhones()
    return watchNotices()
  }, [])

  const waiting = answeredInvitations(invitations)
  // A phone waiting to be let in is shown with its buttons instead.
  const pending = new Set(waiting.map((invitation) => invitation.id))
  const unseen = (notices ?? []).filter(
    (notice) =>
      !notice.seen &&
      !(notice.kind === 'invitation_answered' && notice.invitation !== undefined && pending.has(notice.invitation.id)) &&
      wordsOf(notice) !== null,
  )
  if (waiting.length === 0 && unseen.length === 0) return null

  const see = () => {
    setBusy(true)
    void seeNotices(unseen.map((notice) => notice.id)).finally(() => {
      setBusy(false)
    })
  }

  return (
    <section
      aria-label={t('phones.notices.label')}
      className="flex animate-in flex-col gap-3 px-4 pb-3 duration-300 fade-in slide-in-from-top-2 md:px-6"
    >
      {waiting.map((invitation) => (
        <AnsweredInvitation key={invitation.id} invitation={invitation} />
      ))}
      {unseen.length > 0 && (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-3 rounded-2xl border border-border bg-card px-4 py-3 text-card-foreground">
          <span className="flex size-12 shrink-0 items-center justify-center self-start rounded-xl bg-primary/10 text-primary">
            <Icon name="notice" className="size-6" />
          </span>
          {/* Long lists scroll inside the banner, so the home's tiles stay in sight. */}
          <ul className="flex max-h-48 min-w-48 flex-1 flex-col gap-3 overflow-y-auto">
            {unseen.map((notice) => (
              <NoticeLine key={notice.id} notice={notice} />
            ))}
          </ul>
          <Button
            variant="secondary"
            className="h-auto min-h-14 gap-2 px-6 text-lg aria-busy:opacity-100 max-sm:w-full"
            disabled={busy}
            aria-busy={busy || undefined}
            onClick={see}
          >
            <BusyIcon busy={busy} name="check" className="size-5" />
            {t('phones.notices.seen')}
          </Button>
        </div>
      )}
    </section>
  )
}

/** How many notices "What happened with phones" shows before "Show all". */
const FIRST_NOTICES = 5

/**
 * Under "Phones": every notice of the last 30 days, seen or not, newest
 * first. "Seen" on the main screen never takes one away from here.
 */
export function NoticesList() {
  const { t } = useTranslation()
  const wordsOf = useNoticeWords()
  const notices = useInvitationsStore((state) => state.notices)
  const [all, setAll] = useState(false)
  useEffect(() => {
    void loadNotices()
  }, [])
  const shown = (notices ?? []).filter((notice) => wordsOf(notice) !== null)
  if (shown.length === 0) return null
  const visible = all ? shown : shown.slice(0, FIRST_NOTICES)
  return (
    <div className="flex flex-col gap-3 rounded-xl border border-border p-4">
      <h3 className="flex items-center gap-2 text-lg font-semibold">
        <Icon name="notice" className="size-5 text-muted-foreground" />
        {t('phones.notices.label')}
      </h3>
      <ul className="flex flex-col gap-3">
        {visible.map((notice) => (
          <NoticeLine key={notice.id} notice={notice} />
        ))}
      </ul>
      {!all && shown.length > FIRST_NOTICES && (
        <Button
          variant="secondary"
          className="h-auto min-h-14 text-base"
          onClick={() => {
            setAll(true)
          }}
        >
          {t('phones.notices.showAll', { count: shown.length })}
        </Button>
      )}
    </div>
  )
}

/**
 * The banner, for whoever can change settings (the panel, an admin's
 * phone): the home refuses notices to the others anyway. "Enter the
 * number" opens the screen mounted with settings (`LetInDialog`).
 */
export function NoticesBanner() {
  const canChange = useCanChangeSettings()
  return canChange ? <Banner /> : null
}
