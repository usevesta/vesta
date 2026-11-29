import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { DisplaySettings } from '@/components/shell/DisplaySettings'
import { PageNav, type ShellPage } from '@/components/shell/PageNav'
import { useNow } from '@/lib/use-now'

export interface AppShellProps {
  pages: readonly ShellPage[]
  activePageId: string | null
  onSelectPage: (id: string) => void
  /** Shown above the content (connection state, demo notice). */
  banner?: ReactNode
  /** Extra items at the end of the header, before display settings. */
  headerExtra?: ReactNode
  children?: ReactNode
}

/**
 * Full-screen wall panel layout. Page navigation is a side rail on tablets
 * and a bottom bar on phones; only the content area scrolls.
 */
export function AppShell({ pages, activePageId, onSelectPage, banner, headerExtra, children }: AppShellProps) {
  const { t, i18n } = useTranslation()
  const activePage = pages.find((page) => page.id === activePageId)
  // Quiet ambient line above the title: the day, in the person's language.
  const today = new Intl.DateTimeFormat(i18n.language, { weekday: 'long', day: 'numeric', month: 'long' }).format(
    useNow('minute'),
  )

  return (
    <div data-slot="shell" className="group/shell flex h-dvh w-full flex-col overflow-hidden select-none md:flex-row">
      {pages.length > 1 && (
        <PageNav
          pages={pages}
          activePageId={activePageId}
          onSelectPage={onSelectPage}
          className="order-last md:order-first"
        />
      )}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col pt-[env(safe-area-inset-top)] pr-[env(safe-area-inset-right)]">
        {/* One row on a phone for the everyday header (title, Edit, settings): the
            day line gives way and the title may take two lines. It still wraps
            when there are more buttons than fit, as while arranging. */}
        <header className="flex min-h-20 flex-wrap items-center gap-x-2 gap-y-2 px-4 py-3 sm:gap-x-3 md:px-6 md:pt-4">
          <div className="flex min-w-24 flex-1 flex-col">
            {/* Kept in the layout but not shown where a clock tile already says the day. */}
            <p className="truncate text-sm font-medium text-muted-foreground group-has-[[data-widget=clock]]/shell:invisible first-letter:uppercase max-sm:hidden">
              {today}
            </p>
            <h1 className="text-2xl leading-tight font-semibold tracking-tight max-sm:line-clamp-2 max-sm:break-words sm:truncate md:text-3xl">
              {activePage?.title ?? t('app.name')}
            </h1>
          </div>
          {headerExtra}
          <DisplaySettings />
        </header>
        {banner}
        <main className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 pb-4 md:px-6 md:pb-6">
          {children}
        </main>
      </div>
    </div>
  )
}
